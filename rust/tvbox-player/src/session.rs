//! Native playback from NDK file/range sources or FFmpeg demux, independent of UI.
//!
//! Android owns one demux thread and one synchronous MediaCodec thread per
//! selected track. Packet storage is a fixed byte-budget pool, not a packet-count
//! promise hiding unbounded Vec capacities. Public commands/events contain data
//! only; commands never wait for a codec, channel capacity, or worker shutdown.
//! FFmpeg supplies HLS/DASH/container/RTSP packets, not decoded frames. Its
//! protocol limitations remain explicit; DRM/passthrough/software decode are absent.
//! NDK driver calls cannot be forcibly cancelled or promised a hard timeout.

#[cfg(any(target_os = "android", test))]
use std::time::{Duration, Instant};
use tvbox_media::hdr::HdrDecision;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackSelection {
    Auto,
    Disabled,
    Index(usize),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioMode {
    PcmStereo,
    Passthrough,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Preparing,
    Ready,
    Playing,
    Paused,
    Seeking,
    Ended,
    Failed,
    Released,
}

/// Each track allocates floor(bytes / max_packet_bytes) reusable slots once.
/// Slots held by a decoder or demux are included in this budget. Oversized
/// samples are errors; they never grow a slot or bypass backpressure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketBudget {
    pub bytes: usize,
    pub max_packet_bytes: usize,
}
impl PacketBudget {
    fn slots(self) -> Result<usize, SessionError> {
        if self.max_packet_bytes == 0
            || self.bytes > 64 * 1024 * 1024
            || self.bytes / self.max_packet_bytes < 2
        {
            return Err(SessionError::InvalidConfig);
        }
        let slots = self.bytes / self.max_packet_bytes;
        if slots > 1024 {
            return Err(SessionError::InvalidConfig);
        }
        Ok(slots)
    }
}

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub video: TrackSelection,
    pub audio: TrackSelection,
    /// Optional FFmpeg container subtitle stream. NDK extractor subtitles
    /// remain unavailable because MediaExtractor does not expose decoded text.
    pub subtitle: TrackSelection,
    pub audio_mode: AudioMode,
    /// Convert decoded mono/multichannel PCM to the stereo sink. When false,
    /// mono is duplicated and multichannel input keeps the first front-left /
    /// front-right pair without applying the matrix coefficients.
    pub downmix: bool,
    pub video_budget: PacketBudget,
    pub audio_budget: PacketBudget,
    /// Android Display.HdrCapabilities bit mask; supplied by the host.
    pub display_hdr_types: u32,
    /// Android MediaCodec scaling mode. 1 keeps the full frame inside the
    /// surface, 2 crops to fill it.
    pub video_scaling_mode: u32,
    pub autoplay: bool,
}
impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            video: TrackSelection::Auto,
            audio: TrackSelection::Auto,
            subtitle: TrackSelection::Disabled,
            audio_mode: AudioMode::PcmStereo,
            downmix: true,
            video_budget: PacketBudget {
                bytes: 8 * 1024 * 1024,
                max_packet_bytes: 1024 * 1024,
            },
            audio_budget: PacketBudget {
                bytes: 512 * 1024,
                max_packet_bytes: 64 * 1024,
            },
            display_hdr_types: 0,
            video_scaling_mode: 1,
            autoplay: false,
        }
    }
}
impl SessionConfig {
    pub fn validate(&self) -> Result<(), SessionError> {
        self.video_budget.slots()?;
        self.audio_budget.slots()?;
        if self.audio_mode != AudioMode::PcmStereo {
            return Err(SessionError::UnsupportedPassthrough);
        }
        if self.video == TrackSelection::Disabled && self.audio == TrackSelection::Disabled {
            return Err(SessionError::NoTracks);
        }
        if !(1..=2).contains(&self.video_scaling_mode) {
            return Err(SessionError::InvalidConfig);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionCommand {
    Play,
    Pause,
    Resume,
    /// Seek to the preceding sync sample, decode preroll but do not present it.
    /// A newer seek supersedes an unfinished one. All three owners acknowledge
    /// the latest generation before new packets are allowed through.
    Seek {
        position_us: i64,
    },
    /// Change playback speed in thousandths, bounded to a useful media range.
    /// The clock is re-anchored so changing speed never jumps the position.
    SetSpeed(u32),
    SetDisplayHdrTypes(u32),
    Release,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    UnsupportedPlatform,
    InvalidConfig,
    InvalidState,
    Busy,
    NoTracks,
    InvalidTrack {
        kind: TrackKind,
        index: usize,
    },
    MissingVideoWindow,
    VideoWindowRevoked,
    UnsupportedPassthrough,
    UnsupportedAudio(String),
    UnsupportedVideo(String),
    UnsupportedPcm(i32),
    EncryptedSample,
    PacketTooLarge {
        kind: TrackKind,
        required: usize,
        limit: usize,
    },
    CodecUnavailable {
        kind: TrackKind,
        mime: String,
    },
    Codec {
        kind: TrackKind,
        error: crate::codec::CodecError,
    },
    Audio(crate::native_audio::AudioError),
    Extractor(String),
    Thread(String),
    InvalidTimestamp,
    InvalidPcm,
    DecoderEosTimeout(TrackKind),
    AudioDrainTimeout,
    AudioWriteTimeout,
    WindowDataspace,
    WindowGeometry(i32),
    Allocation,
}
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub index: usize,
    pub kind: TrackKind,
    pub mime: String,
    pub duration_us: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}
#[derive(Clone, Debug)]
pub enum SessionEvent {
    /// All container tracks discovered before decoder selection. Subtitle
    /// tracks are surfaced here so the UI can offer the embedded subtitle
    /// picker even though their rendering remains owned by tvbox-subtitle.
    EmbeddedTracks {
        generation: u64,
        tracks: Vec<TrackInfo>,
    },
    /// A bounded text subtitle packet from the selected FFmpeg subtitle
    /// stream. The app converts these packets into its shared subtitle track.
    EmbeddedSubtitle {
        generation: u64,
        track: usize,
        pts_us: i64,
        duration_us: i64,
        text: String,
    },
    Prepared {
        video: Option<TrackInfo>,
        audio: Option<TrackInfo>,
    },
    DecoderSelected {
        generation: u64,
        kind: TrackKind,
        mime: String,
        dolby_base_fallback: bool,
    },
    StateChanged {
        generation: u64,
        state: SessionState,
    },
    SeekCompleted {
        generation: u64,
        position_us: i64,
    },
    /// Logical reset, before the video owner applies the producer setting.
    HdrResetRequested {
        generation: u64,
    },
    /// Applied only to this session's independently owned video producer.
    /// This does not assert a physical HDMI mode or hardware tone mapping.
    Hdr {
        generation: u64,
        decision: Option<HdrDecision>,
        dataspace: i32,
    },
    VideoRendered {
        generation: u64,
        pts_us: i64,
    },
    Ended {
        generation: u64,
    },
    Error(SessionError),
    Released,
    EventsDropped(u64),
}
#[derive(Clone, Copy, Debug)]
pub struct SessionSnapshot {
    pub generation: u64,
    pub state: SessionState,
    pub position_us: i64,
}

/// Media time advances only while running, on a monotonic Instant clock. Seek
/// replaces the anchor; pause/resume cannot accumulate wall-clock pause time.
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Debug)]
struct MediaClock {
    position_us: i64,
    anchor: Instant,
    running: bool,
    speed_milli: u32,
}
#[cfg(any(target_os = "android", test))]
impl MediaClock {
    fn new(now: Instant) -> Self {
        Self {
            position_us: 0,
            anchor: now,
            running: false,
            speed_milli: 1000,
        }
    }
    fn position(&self, now: Instant) -> i64 {
        let elapsed = if self.running {
            now.saturating_duration_since(self.anchor)
                .as_micros()
                .saturating_mul(self.speed_milli as u128)
                .checked_div(1000)
                .unwrap_or(u128::MAX)
                .min(i64::MAX as u128) as i64
        } else {
            0
        };
        self.position_us.saturating_add(elapsed)
    }
    fn set_running(&mut self, running: bool, now: Instant) {
        self.position_us = self.position(now);
        self.anchor = now;
        self.running = running;
    }
    fn seek(&mut self, position_us: i64, now: Instant) {
        self.position_us = position_us;
        self.anchor = now;
    }
    fn set_speed(&mut self, speed_milli: u32, now: Instant) {
        self.position_us = self.position(now);
        self.anchor = now;
        self.speed_milli = speed_milli;
    }
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone)]
struct Control {
    generation: u64,
    state: SessionState,
    wants_play: bool,
    prepared: bool,
    seek_pending: bool,
    target_us: i64,
    display_types: u32,
    clock: MediaClock,
}
#[cfg(any(target_os = "android", test))]
impl Control {
    fn new(config: &SessionConfig, now: Instant) -> Self {
        Self {
            generation: 1,
            state: SessionState::Preparing,
            wants_play: config.autoplay,
            prepared: false,
            seek_pending: false,
            target_us: 0,
            display_types: config.display_hdr_types,
            clock: MediaClock::new(now),
        }
    }
    fn apply(&mut self, command: SessionCommand, now: Instant) -> Result<(), SessionError> {
        if matches!(self.state, SessionState::Released | SessionState::Failed) {
            return if command == SessionCommand::Release {
                Ok(())
            } else {
                Err(SessionError::InvalidState)
            };
        }
        match command {
            SessionCommand::Play | SessionCommand::Resume => {
                if matches!(
                    self.state,
                    SessionState::Ended | SessionState::Released | SessionState::Failed
                ) {
                    return Err(SessionError::InvalidState);
                }
                self.wants_play = true;
                if self.prepared && !self.seek_pending {
                    self.clock.set_running(true, now);
                    self.state = SessionState::Playing;
                }
            }
            SessionCommand::Pause => {
                self.wants_play = false;
                self.clock.set_running(false, now);
                if self.prepared && !self.seek_pending && self.state != SessionState::Ended {
                    self.state = SessionState::Paused;
                }
            }
            SessionCommand::Seek { position_us } => {
                if position_us < 0 {
                    return Err(SessionError::InvalidTimestamp);
                }
                let next = self
                    .generation
                    .checked_add(1)
                    .ok_or(SessionError::InvalidState)?;
                self.generation = next;
                self.target_us = position_us;
                self.seek_pending = true;
                self.state = SessionState::Seeking;
                self.clock.set_running(false, now);
                self.clock.seek(position_us, now);
            }
            SessionCommand::SetSpeed(speed_milli) => {
                if !(250..=4000).contains(&speed_milli) {
                    return Err(SessionError::InvalidConfig);
                }
                self.clock.set_speed(speed_milli, now);
            }
            SessionCommand::SetDisplayHdrTypes(types) => {
                self.display_types = types;
            }
            SessionCommand::Release => {
                self.generation = self
                    .generation
                    .checked_add(1)
                    .ok_or(SessionError::InvalidState)?;
                self.state = SessionState::Released;
                self.clock.set_running(false, now);
            }
        }
        Ok(())
    }
    fn owners_ready(&mut self, now: Instant) {
        self.prepared = true;
        self.state = if self.wants_play {
            SessionState::Playing
        } else if self.seek_pending {
            SessionState::Paused
        } else {
            SessionState::Ready
        };
        self.seek_pending = false;
        self.clock.set_running(self.wants_play, now);
    }
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct PcmLayout {
    normalize: bool,
    source: [i8; 8],
}
#[cfg(any(target_os = "android", test))]
impl PcmLayout {
    fn new(channels: i32, mask: Option<i32>) -> Result<Self, SessionError> {
        let default = match channels {
            1 => 0x4,
            2 => 0xc,
            3 => 0x1c,
            4 => 0xcc,
            5 => 0xdc,
            6 => 0xfc,
            7 => 0x4fc,
            8 => 0x18fc,
            _ => return Err(SessionError::InvalidPcm),
        };
        let mask = mask.filter(|m| *m != 0).unwrap_or(default) as u32;
        // Android PCM channels are interleaved in ascending position-mask order.
        // Support FL, FR, FC, LFE, BL, BR, BC, SL, SR. Index masks and
        // front-wide/top/haptic layouts cannot be guessed safely.
        if mask & !0x1cfc != 0 || mask.count_ones() != channels as u32 {
            return Err(SessionError::UnsupportedAudio(
                "unsupported PCM position mask".into(),
            ));
        }
        let direct = matches!(
            (channels, mask),
            (1, 4 | 16) | (2, 0xc) | (3, 0x1c) | (6, 0xfc) | (8, 0x18fc)
        );
        let mut source = [-1; 8];
        for (slot, bit) in [4_u32, 8, 16, 32, 64, 128, 2048, 4096]
            .into_iter()
            .enumerate()
        {
            if mask & bit != 0 {
                source[slot] = (mask & (bit - 1)).count_ones() as i8;
            }
        }
        if mask & 1024 != 0 {
            // Rear center contributes equally to L/R (0.5 each). Reuse the
            // existing rear/side slots, whose matrix coefficients are identical.
            let pair = if mask & (2048 | 4096) == 0 {
                (6, 7)
            } else if mask & (64 | 128) == 0 {
                (4, 5)
            } else {
                return Err(SessionError::UnsupportedAudio(
                    "rear center plus both rear and side pairs".into(),
                ));
            };
            let index = (mask & 1023).count_ones() as i8;
            source[pair.0] = index;
            source[pair.1] = index;
        }
        Ok(Self {
            normalize: !direct,
            source,
        })
    }
    fn downmix(
        self,
        input: &[u8],
        stereo: &mut [i16],
        scratch: &mut [u8],
        channels: i32,
        encoding: i32,
        frames: usize,
        enabled: bool,
    ) -> bool {
        let sample_bytes = match encoding {
            2 => 2,
            4 => 4,
            _ => return false,
        };
        if frames == 0
            || !(1..=8).contains(&channels)
            || frames > i32::MAX as usize
            || frames > 256
            || input.len() != frames * channels as usize * sample_bytes
            || stereo.len() < frames * 2
        {
            return false;
        }
        if !enabled && channels > 2 {
            let sample_bytes = match encoding {
                2 => 2,
                4 => 4,
                _ => return false,
            };
            let needed = frames * 2 * sample_bytes;
            if scratch.len() < needed {
                return false;
            }
            let target = &mut scratch[..needed];
            for frame in 0..frames {
                let from = frame * channels as usize * sample_bytes;
                let to = frame * 2 * sample_bytes;
                target[to..to + sample_bytes].copy_from_slice(&input[from..from + sample_bytes]);
                target[to + sample_bytes..to + sample_bytes * 2]
                    .copy_from_slice(&input[from + sample_bytes..from + sample_bytes * 2]);
            }
            return crate::hot_paths::tvbox_rust_downmix(
                target.as_ptr(),
                target.len(),
                stereo.as_mut_ptr().cast(),
                frames * 4,
                2,
                encoding,
                frames as i32,
            );
        }
        let (source, channels) = if enabled && self.normalize {
            let needed = frames * 8 * sample_bytes;
            if scratch.len() < needed {
                return false;
            }
            let target = &mut scratch[..needed];
            target.fill(0);
            for frame in 0..frames {
                for (slot, index) in self.source.into_iter().enumerate() {
                    if index >= 0 {
                        let from = (frame * channels as usize + index as usize) * sample_bytes;
                        let to = (frame * 8 + slot) * sample_bytes;
                        target[to..to + sample_bytes]
                            .copy_from_slice(&input[from..from + sample_bytes]);
                    }
                }
            }
            (&*target, 8)
        } else {
            (input, channels)
        };
        crate::hot_paths::tvbox_rust_downmix(
            source.as_ptr(),
            source.len(),
            stereo.as_mut_ptr().cast(),
            frames * 4,
            channels,
            encoding,
            frames as i32,
        )
    }
}

#[cfg(any(target_os = "android", test))]
fn all_dolby_annex_b(data: &[u8]) -> bool {
    let mut at = 0;
    if data.is_empty() {
        return false;
    }
    while at < data.len() {
        let width = if data[at..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if data[at..].starts_with(&[0, 0, 1]) {
            3
        } else {
            return false;
        };
        let start = at + width;
        if start + 2 > data.len() || !matches!((data[start] >> 1) & 63, 62 | 63) {
            return false;
        }
        at = (start + 2..data.len())
            .find(|&i| data[i..].starts_with(&[0, 0, 1]) || data[i..].starts_with(&[0, 0, 0, 1]))
            .unwrap_or(data.len());
    }
    true
}

#[cfg(any(target_os = "android", test))]
fn valid_adts(data: &[u8]) -> bool {
    let mut at = 0;
    while at < data.len() {
        let Some(header) = data.get(at..at + 7) else {
            return false;
        };
        if header[0] != 0xff
            || header[1] & 0xf6 != 0xf0
            || ((header[2] >> 2) & 15) >= 13
            || header[6] & 3 != 0
        {
            return false;
        }
        let bytes = ((header[3] as usize & 3) << 11)
            | ((header[4] as usize) << 3)
            | (header[5] as usize >> 5);
        let header_bytes = if header[1] & 1 != 0 { 7 } else { 9 };
        if bytes < header_bytes || bytes > data.len() - at {
            return false;
        }
        at += bytes;
    }
    !data.is_empty()
}

#[cfg(target_os = "android")]
pub mod android {
    use super::*;
    use crate::codec::android::{NativeDecoder, NativeFormat, OutputEvent};
    use crate::extractor::{android::NativeExtractor, SeekMode};
    use crate::ffmpeg_demux::{self as ffmpeg, Demux as FfmpegDemux};
    use crate::native_audio::{android::NativeAudio, AudioSpec, PcmFormat};
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::fs::File;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
    use std::thread;
    use tvbox_media::hdr::{Color, HdrEvidence};

    const POLL: Duration = Duration::from_millis(2);
    const EOS_TIMEOUT_US: i64 = 10_000_000;
    const PCM_CHUNK_FRAMES: usize = 256;
    const EOS: u32 = 4;
    const CODEC_CONFIG: u32 = 2;
    const EVENT_CAP: usize = 128;

    #[link(name = "nativewindow")]
    extern "C" {
        fn ANativeWindow_acquire(window: *mut c_void);
        fn ANativeWindow_release(window: *mut c_void);
        fn ANativeWindow_setBuffersGeometry(
            window: *mut c_void,
            width: i32,
            height: i32,
            format: i32,
        ) -> i32;
    }
    struct WindowReference(NonNull<c_void>);
    unsafe impl Send for WindowReference {}
    impl Drop for WindowReference {
        fn drop(&mut self) {
            unsafe { ANativeWindow_release(self.0.as_ptr()) };
        }
    }
    struct WindowStorage {
        reference: Option<WindowReference>,
        active: bool,
        cleanup_pending: bool,
    }
    struct WindowLife {
        gate: Mutex<WindowStorage>,
        revoked: AtomicBool,
        released: AtomicBool,
    }
    impl WindowLife {
        fn finish_owner(&self) {
            let mut storage = lock(&self.gate);
            storage.active = false;
            // The decoder has already been deleted and released its own window
            // reference. Publish acknowledgement only after this release returns.
            drop(storage.reference.take());
            self.released.store(true, Ordering::Release);
        }
    }
    /// A safe revocation/acknowledgement handle. Clones retain lifecycle state,
    /// not additional producer references. Keep one across Surface destruction.
    #[derive(Clone)]
    pub struct VideoWindowControl {
        life: Arc<WindowLife>,
    }
    impl VideoWindowControl {
        /// Publish revocation immediately. No new owner may configure afterwards.
        /// An idle reference is released on a small cleanup thread, independently
        /// of an HTTP probe/read still unwinding; active owners release on exit.
        /// The bool is an acknowledgement, not a hard native-driver deadline.
        pub fn revoke(&self) -> Result<bool, SessionError> {
            self.life.revoked.store(true, Ordering::Release);
            self.release_idle()
        }
        fn release_idle(&self) -> Result<bool, SessionError> {
            if self.is_released() {
                return Ok(true);
            }
            let mut storage = match self.life.gate.try_lock() {
                Ok(storage) => storage,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => return Ok(false),
            };
            if !storage.active && !storage.cleanup_pending {
                storage.cleanup_pending = true;
                let life = Arc::clone(&self.life);
                if let Err(error) = thread::Builder::new()
                    .name("tvbox-window-release".into())
                    .spawn(move || {
                        let mut storage = lock(&life.gate);
                        if !storage.active {
                            drop(storage.reference.take());
                            life.released.store(true, Ordering::Release);
                        }
                        storage.cleanup_pending = false;
                    })
                {
                    storage.cleanup_pending = false;
                    return Err(SessionError::Thread(error.to_string()));
                }
            }
            Ok(self.is_released())
        }
        pub fn is_revoked(&self) -> bool {
            self.life.revoked.load(Ordering::Acquire)
        }
        /// True means the codec was deleted and every session-owned producer
        /// reference was released, with no future session calls into that window.
        pub fn is_released(&self) -> bool {
            self.life.released.load(Ordering::Acquire)
        }
        /// Request producer buffer dimensions without changing the UI child
        /// surface. The consumer remains full size and SurfaceFlinger applies
        /// the codec scaling policy. Drivers may reject a live resize.
        pub fn set_buffers_geometry(&self, width: u32, height: u32) -> Result<(), SessionError> {
            if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
                return Err(SessionError::InvalidConfig);
            }
            let width = i32::try_from(width).map_err(|_| SessionError::InvalidConfig)?;
            let height = i32::try_from(height).map_err(|_| SessionError::InvalidConfig)?;
            let storage = lock(&self.life.gate);
            if self.is_revoked() {
                return Err(SessionError::VideoWindowRevoked);
            }
            let reference = storage
                .reference
                .as_ref()
                .ok_or(SessionError::VideoWindowRevoked)?;
            let status =
                unsafe { ANativeWindow_setBuffersGeometry(reference.0.as_ptr(), width, height, 0) };
            if status == 0 {
                Ok(())
            } else {
                Err(SessionError::WindowGeometry(status))
            }
        }
        /// For a background lifecycle waiter, not the UI thread. Polls atomics
        /// only; timeout=false never means the consumer can safely be destroyed.
        /// NDK configure/start/stop/delete/release calls cannot be interrupted.
        pub fn wait_released(&self, timeout: Duration) -> bool {
            let start = Instant::now();
            while !self.is_released() {
                let elapsed = start.elapsed();
                if elapsed >= timeout {
                    return false;
                }
                thread::sleep(POLL.min(timeout - elapsed));
            }
            true
        }
    }
    /// An acquired producer reserved exclusively for this playback session.
    /// The host may use its primary window only if its UI uses another producer.
    pub struct VideoWindow {
        control: VideoWindowControl,
    }
    impl VideoWindow {
        /// # Safety
        /// `window` must be live and exclusively reserved for video playback.
        /// Keep its consumer alive until control().is_released(), not merely
        /// until revoke() returns or the HTTP/demux session reports cancellation.
        pub unsafe fn acquire(window: *mut c_void) -> Result<Self, SessionError> {
            let window = NonNull::new(window).ok_or(SessionError::MissingVideoWindow)?;
            unsafe { ANativeWindow_acquire(window.as_ptr()) };
            Ok(Self {
                control: VideoWindowControl {
                    life: Arc::new(WindowLife {
                        gate: Mutex::new(WindowStorage {
                            reference: Some(WindowReference(window)),
                            active: false,
                            cleanup_pending: false,
                        }),
                        revoked: AtomicBool::new(false),
                        released: AtomicBool::new(false),
                    }),
                },
            })
        }
        pub fn control(&self) -> VideoWindowControl {
            self.control.clone()
        }
        pub fn revoke(&self) -> Result<bool, SessionError> {
            self.control.revoke()
        }
        fn begin_owner(&self) -> Result<WindowOwner, SessionError> {
            let mut storage = lock(&self.control.life.gate);
            if self.control.is_revoked() || storage.reference.is_none() || storage.active {
                return Err(SessionError::VideoWindowRevoked);
            }
            storage.active = true;
            Ok(WindowOwner {
                life: Arc::clone(&self.control.life),
            })
        }
        fn with_native<T>(
            &self,
            call: impl FnOnce(*mut c_void) -> Result<T, SessionError>,
        ) -> Result<T, SessionError> {
            let storage = lock(&self.control.life.gate);
            if self.control.is_revoked() {
                return Err(SessionError::VideoWindowRevoked);
            }
            let reference = storage
                .reference
                .as_ref()
                .ok_or(SessionError::VideoWindowRevoked)?;
            call(reference.0.as_ptr())
        }
    }
    impl Drop for VideoWindow {
        fn drop(&mut self) {
            let _ = self.control.release_idle();
        }
    }
    struct WindowOwner {
        life: Arc<WindowLife>,
    }
    impl Drop for WindowOwner {
        fn drop(&mut self) {
            self.life.finish_owner();
        }
    }

    struct Shared {
        // This gate linearizes command generations with video releases/HDR and
        // each small audio write. UI calls use try_lock, never a blocking lock.
        control: Mutex<Control>,
        cancel: AtomicBool,
        done: AtomicBool,
        video_window: Option<VideoWindowControl>,
        video_scaling_mode: u32,
        downmix: bool,
        demux_ack: AtomicU64,
        video_ack: AtomicU64,
        audio_ack: AtomicU64,
        video_ready: AtomicBool,
        audio_ready: AtomicBool,
        video_eos: AtomicU64,
        audio_eos: AtomicU64,
        network_bytes: AtomicU64,
        events: Mutex<VecDeque<SessionEvent>>,
        dropped_events: AtomicU64,
    }
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }
    impl Shared {
        fn should_stop(&self) -> bool {
            self.cancel.load(Ordering::Acquire)
                || self
                    .video_window
                    .as_ref()
                    .is_some_and(VideoWindowControl::is_revoked)
        }
        fn snapshot(&self) -> Control {
            lock(&self.control).clone()
        }
        fn event(&self, event: SessionEvent) {
            let mut events = lock(&self.events);
            if events.len() == EVENT_CAP {
                events.pop_front();
                self.dropped_events.fetch_add(1, Ordering::Relaxed);
            }
            events.push_back(event);
        }
        fn event_nonblocking(&self, event: SessionEvent) {
            let mut events = match self.events.try_lock() {
                Ok(events) => events,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    self.dropped_events.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            };
            if events.len() == EVENT_CAP {
                events.pop_front();
                self.dropped_events.fetch_add(1, Ordering::Relaxed);
            }
            events.push_back(event);
        }
        fn failed(&self, error: SessionError) {
            let mut control = lock(&self.control);
            if self.should_stop() {
                return;
            }
            control.state = SessionState::Failed;
            control.clock.set_running(false, Instant::now());
            self.event(SessionEvent::Error(error));
            self.event(SessionEvent::StateChanged {
                generation: control.generation,
                state: control.state,
            });
            self.cancel.store(true, Ordering::Release);
        }
        fn current(&self, generation: u64) -> bool {
            !self.should_stop() && lock(&self.control).generation == generation
        }
    }

    enum DemuxBackend {
        Ndk(NativeExtractor),
        Ffmpeg(FfmpegDemux),
    }
    impl DemuxBackend {
        fn seek(&mut self, position_us: i64, initial: bool) -> Result<(), SessionError> {
            match self {
                Self::Ndk(extractor) => extractor
                    .seek(position_us, SeekMode::PreviousSync)
                    .map_err(extract_error),
                // Live RTSP/HLS need not be seekable just to start at their first packet.
                Self::Ffmpeg(_) if initial && position_us == 0 => Ok(()),
                Self::Ffmpeg(demux) => demux.seek(position_us).map_err(ffmpeg_error),
            }
        }
    }
    fn ffmpeg_error(error: ffmpeg::DemuxError) -> SessionError {
        SessionError::Extractor(format!("FFmpeg: {error}"))
    }

    pub struct PlaybackSession {
        shared: Arc<Shared>,
    }
    impl PlaybackSession {
        /// Moves the File into the extractor owner. No probing/codec I/O occurs
        /// on the caller thread. Errors after spawn arrive as Error events.
        pub fn open(
            file: File,
            offset: u64,
            length: u64,
            window: Option<VideoWindow>,
            config: SessionConfig,
        ) -> Result<Self, SessionError> {
            Self::open_source(
                move |_| {
                    NativeExtractor::from_file(file, offset, length)
                        .map(DemuxBackend::Ndk)
                        .map_err(extract_error)
                },
                window,
                config,
            )
        }

        /// Open a whole file on the demux owner, including File::open/metadata.
        /// The caller submits only a path; no filesystem I/O runs on the UI.
        pub fn open_path(
            path: std::path::PathBuf,
            window: Option<VideoWindow>,
            config: SessionConfig,
        ) -> Result<Self, SessionError> {
            Self::open_source(
                move |shared| {
                    if shared.should_stop() {
                        return Err(SessionError::InvalidState);
                    }
                    let file = File::open(path)
                        .map_err(|error| SessionError::Extractor(format!("open file: {error}")))?;
                    let length = file
                        .metadata()
                        .map_err(|error| {
                            SessionError::Extractor(format!("file metadata: {error}"))
                        })?
                        .len();
                    if shared.should_stop() {
                        return Err(SessionError::InvalidState);
                    }
                    NativeExtractor::from_file(file, 0, length)
                        .map(DemuxBackend::Ndk)
                        .map_err(extract_error)
                },
                window,
                config,
            )
        }

        /// Probe and open range-backed HTTP on the demux owner, never the UI
        /// caller. The extractor owns its data source until all decoding ends.
        pub fn open_http(
            uri: String,
            headers: Vec<(String, String)>,
            cache_directory: Option<std::path::PathBuf>,
            range_pool: tvbox_network::BufferPool,
            window: Option<VideoWindow>,
            config: SessionConfig,
        ) -> Result<Self, SessionError> {
            Self::open_source(
                move |shared| {
                    let observed = Arc::clone(shared);
                    let cancellation = tvbox_network::CancellationToken::with_observer(move || {
                        observed.should_stop()
                    });
                    let source = crate::http_source::OwnedHttpDataSource::open(
                        &uri,
                        &headers,
                        cache_directory.as_deref(),
                        range_pool,
                        cancellation,
                    )
                    .map_err(|error| {
                        SessionError::Extractor(format!("HTTP data source: {error}"))
                    })?;
                    NativeExtractor::from_http(source)
                        .map(DemuxBackend::Ndk)
                        .map_err(extract_error)
                },
                window,
                config,
            )
        }

        /// FFmpeg owns HLS/DASH/container/RTSP demux on the existing demux
        /// thread; MediaCodec, AAudio and window ownership remain unchanged.
        pub fn open_ffmpeg(
            uri: String,
            headers: Vec<(String, String)>,
            window: Option<VideoWindow>,
            config: SessionConfig,
        ) -> Result<Self, SessionError> {
            Self::open_source(
                move |shared| {
                    let observed = Arc::clone(shared);
                    let cancellation = tvbox_network::CancellationToken::with_observer(move || {
                        observed.should_stop()
                    });
                    let mut parsed = tvbox_network::Headers::new();
                    for (name, value) in headers {
                        parsed
                            .set(&name, &value)
                            .map_err(|_| SessionError::InvalidConfig)?;
                    }
                    FfmpegDemux::open(&uri, &parsed, cancellation)
                        .map(DemuxBackend::Ffmpeg)
                        .map_err(ffmpeg_error)
                },
                window,
                config,
            )
        }

        fn open_source<F>(
            source: F,
            window: Option<VideoWindow>,
            config: SessionConfig,
        ) -> Result<Self, SessionError>
        where
            F: FnOnce(&Arc<Shared>) -> Result<DemuxBackend, SessionError> + Send + 'static,
        {
            config.validate()?;
            let shared = Arc::new(Shared {
                control: Mutex::new(Control::new(&config, Instant::now())),
                cancel: AtomicBool::new(false),
                done: AtomicBool::new(false),
                video_window: window.as_ref().map(VideoWindow::control),
                video_scaling_mode: config.video_scaling_mode,
                downmix: config.downmix,
                demux_ack: AtomicU64::new(0),
                video_ack: AtomicU64::new(0),
                audio_ack: AtomicU64::new(0),
                video_ready: AtomicBool::new(false),
                audio_ready: AtomicBool::new(false),
                video_eos: AtomicU64::new(0),
                audio_eos: AtomicU64::new(0),
                network_bytes: AtomicU64::new(0),
                events: Mutex::new(VecDeque::with_capacity(EVENT_CAP)),
                dropped_events: AtomicU64::new(0),
            });
            let worker = Arc::clone(&shared);
            thread::Builder::new()
                .name("tvbox-native-demux".into())
                .spawn(move || {
                    if let Err(error) = source(&worker)
                        .and_then(|extractor| demux(extractor, window, config, &worker))
                    {
                        worker.failed(error);
                    }
                    {
                        let mut c = lock(&worker.control);
                        if c.state != SessionState::Failed && c.state != SessionState::Released {
                            c.state = SessionState::Released;
                            c.clock.set_running(false, Instant::now());
                            worker.event(SessionEvent::StateChanged {
                                generation: c.generation,
                                state: c.state,
                            });
                        }
                    }
                    worker.done.store(true, Ordering::Release);
                    worker.event(SessionEvent::Released);
                })
                .map_err(|e| SessionError::Thread(e.to_string()))?;
            Ok(Self { shared })
        }
        /// Nonblocking latest-command mailbox shared by all native owners. Busy
        /// means a presentation is committing; retry later, never block the UI.
        pub fn command(&self, command: SessionCommand) -> Result<u64, SessionError> {
            let mut c = match self.shared.control.try_lock() {
                Ok(c) => c,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => return Err(SessionError::Busy),
            };
            if self.shared.should_stop() {
                return if command == SessionCommand::Release {
                    Ok(c.generation)
                } else {
                    Err(SessionError::InvalidState)
                };
            }
            c.apply(command, Instant::now())?;
            if matches!(
                command,
                SessionCommand::Seek { .. } | SessionCommand::Release
            ) {
                // The video owner applies the physical BT709 reset before its
                // seek acknowledgement. This event is only the logical reset.
                self.shared
                    .event_nonblocking(SessionEvent::HdrResetRequested {
                        generation: c.generation,
                    });
            }
            if command == SessionCommand::Release {
                self.shared.cancel.store(true, Ordering::Release);
            }
            self.shared.event_nonblocking(SessionEvent::StateChanged {
                generation: c.generation,
                state: c.state,
            });
            Ok(c.generation)
        }
        pub fn snapshot(&self) -> Result<SessionSnapshot, SessionError> {
            let c = match self.shared.control.try_lock() {
                Ok(c) => c,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => return Err(SessionError::Busy),
            };
            Ok(SessionSnapshot {
                generation: c.generation,
                state: c.state,
                position_us: c.clock.position(Instant::now()),
            })
        }
        /// Total compressed bytes consumed by the demuxer for this session.
        /// The counter is monotonic and lock free so the activity can sample a
        /// live rate without touching decoder queues.
        pub fn network_bytes(&self) -> u64 {
            self.shared.network_bytes.load(Ordering::Relaxed)
        }
        pub fn try_event(&self) -> Option<SessionEvent> {
            let mut events = match self.shared.events.try_lock() {
                Ok(e) => e,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => return None,
            };
            let dropped = self.shared.dropped_events.swap(0, Ordering::Relaxed);
            if dropped != 0 {
                return Some(SessionEvent::EventsDropped(dropped));
            }
            events.pop_front()
        }
        pub fn video_window_control(&self) -> Option<VideoWindowControl> {
            self.shared.video_window.clone()
        }
        /// Nonblocking revocation publication, independent of demux HTTP unwind.
        /// An in-flight driver call may finish; keep the consumer alive until
        /// is_video_window_released() is true. No hard shutdown timeout exists.
        pub fn revoke_video_window(&self) -> Result<bool, SessionError> {
            let _ = self.command(SessionCommand::Release);
            self.shared.cancel.store(true, Ordering::Release);
            match self.shared.video_window.as_ref() {
                Some(window) => window.revoke(),
                None => Ok(true),
            }
        }
        pub fn is_video_window_released(&self) -> bool {
            self.shared
                .video_window
                .as_ref()
                .is_none_or(VideoWindowControl::is_released)
        }
        /// Background waiter only. False leaves consumer lifetime obligations intact.
        pub fn wait_video_window_released(&self, timeout: Duration) -> bool {
            self.shared
                .video_window
                .as_ref()
                .is_none_or(|window| window.wait_released(timeout))
        }
        /// Demux/audio completion only. Window acknowledgement has its own API,
        /// so Surface destruction need not wait for a blocked HTTP request.
        pub fn is_released(&self) -> bool {
            self.shared.done.load(Ordering::Acquire)
        }
    }
    impl Drop for PlaybackSession {
        fn drop(&mut self) {
            // Explicit Release provides a linearized generation fence. Drop is
            // emergency cancellation and never joins/blocks the caller.
            let _ = self.revoke_video_window();
        }
    }

    struct Packet {
        generation: u64,
        pts_us: i64,
        flags: u32,
        len: usize,
        storage: Vec<u8>,
        config: Option<Selected>,
        prepared: bool,
        discard: bool,
    }
    struct Pool {
        free: Vec<Vec<u8>>,
        ready: VecDeque<Packet>,
        eos: Option<u64>,
    }
    struct PacketQueue {
        pool: Mutex<Pool>,
        limit: usize,
    }
    impl PacketQueue {
        fn new(budget: PacketBudget) -> Result<Arc<Self>, SessionError> {
            let slots = budget.slots()?;
            let mut free = Vec::with_capacity(slots);
            for _ in 0..slots {
                let mut storage = Vec::new();
                storage
                    .try_reserve_exact(budget.max_packet_bytes)
                    .map_err(|_| SessionError::Allocation)?;
                storage.resize(budget.max_packet_bytes, 0);
                free.push(storage);
            }
            Ok(Arc::new(Self {
                pool: Mutex::new(Pool {
                    free,
                    ready: VecDeque::with_capacity(slots),
                    eos: None,
                }),
                limit: budget.max_packet_bytes,
            }))
        }
        fn clear(&self) {
            let mut pool = lock(&self.pool);
            while let Some(packet) = pool.ready.pop_front() {
                pool.free.push(packet.storage);
            }
            pool.eos = None;
        }
        fn take_storage(&self) -> Option<Vec<u8>> {
            lock(&self.pool).free.pop()
        }
        fn recycle(&self, storage: Vec<u8>) {
            lock(&self.pool).free.push(storage);
        }
        fn push(&self, packet: Packet) {
            lock(&self.pool).ready.push_back(packet);
        }
        fn pop(&self) -> Option<Packet> {
            lock(&self.pool).ready.pop_front()
        }
        fn mark_eos(&self, generation: u64) {
            lock(&self.pool).eos = Some(generation);
        }
        fn at_eos(&self, generation: u64) -> bool {
            let p = lock(&self.pool);
            p.ready.is_empty() && p.eos == Some(generation)
        }
    }
    struct Selected {
        info: TrackInfo,
        format: NativeFormat,
        base_format: Option<NativeFormat>,
        nal_length_bytes: Option<u8>,
        strip_dolby: bool,
        adts: bool,
    }
    fn rational_u16(value: ffmpeg::Rational, scale: i64) -> Result<u16, SessionError> {
        if value.num < 0 || value.den <= 0 {
            return Err(SessionError::UnsupportedVideo(
                "invalid HDR rational".into(),
            ));
        }
        let scaled =
            (value.num as i128 * scale as i128 + value.den as i128 / 2) / value.den as i128;
        u16::try_from(scaled).map_err(|_| {
            SessionError::UnsupportedVideo("HDR rational outside Android descriptor range".into())
        })
    }
    fn static_descriptor(
        metadata: &ffmpeg::StaticMetadata,
    ) -> Result<Option<[u8; 25]>, SessionError> {
        let Some(mastering) = &metadata.mastering_display else {
            return Ok(None);
        };
        if !mastering.has_primaries || !mastering.has_luminance {
            return Ok(None);
        }
        let mut descriptor = [0_u8; 25];
        let mut at = 1;
        for xy in mastering
            .primaries
            .iter()
            .chain(std::iter::once(&mastering.white_point))
        {
            for value in xy {
                descriptor[at..at + 2]
                    .copy_from_slice(&rational_u16(*value, 50_000)?.to_le_bytes());
                at += 2;
            }
        }
        for value in [
            rational_u16(mastering.max_luminance, 1)?,
            rational_u16(mastering.min_luminance, 10_000)?,
            u16::try_from(metadata.content_light.map_or(0, |v| v.max_cll)).map_err(|_| {
                SessionError::UnsupportedVideo("CLL outside descriptor range".into())
            })?,
            u16::try_from(metadata.content_light.map_or(0, |v| v.max_fall)).map_err(|_| {
                SessionError::UnsupportedVideo("FALL outside descriptor range".into())
            })?,
        ] {
            descriptor[at..at + 2].copy_from_slice(&value.to_le_bytes());
            at += 2;
        }
        if tvbox_media::metadata::Mastering::android(&descriptor).is_none() {
            return Err(SessionError::UnsupportedVideo(
                "invalid mastering descriptor".into(),
            ));
        }
        Ok(Some(descriptor))
    }
    fn dv_key(metadata: &ffmpeg::StaticMetadata) -> Option<[u8; 9]> {
        metadata.dolby_vision.map(|v| {
            [
                v.version_major,
                v.version_minor,
                v.profile,
                v.level,
                v.rpu_present as u8,
                v.enhancement_layer as u8,
                v.base_layer as u8,
                v.base_layer_compatibility_id,
                0,
            ]
        })
    }
    fn ffmpeg_format(track: &ffmpeg::Track) -> Result<Selected, SessionError> {
        let kind = match track.kind {
            ffmpeg::TrackKind::Video => TrackKind::Video,
            ffmpeg::TrackKind::Audio => TrackKind::Audio,
            ffmpeg::TrackKind::Subtitle | ffmpeg::TrackKind::Other => {
                return Err(SessionError::NoTracks)
            }
        };
        let base_mime = track.mime.ok_or_else(|| {
            SessionError::Extractor(format!("unsupported FFmpeg codec {}", track.codec_id))
        })?;
        let dv = track.metadata.dolby_vision;
        if dv.is_some_and(|v| {
            base_mime != "video/hevc"
                || v.version_major != 1
                || !matches!(v.profile, 5 | 7 | 8)
                || !(1..=13).contains(&v.level)
                || !v.rpu_present
                || !v.base_layer
        }) {
            return Err(SessionError::UnsupportedVideo(
                "invalid/unsupported Dolby Vision configuration".into(),
            ));
        }
        let base_allowed = dv.is_some_and(|v| {
            v.profile == 7 || (v.profile == 8 && matches!(v.base_layer_compatibility_id, 1 | 2 | 4))
        });
        let descriptor = static_descriptor(&track.metadata)?;
        let adts = base_mime == "audio/mp4a-latm" && track.extradata.is_empty();
        let build = |mime: &str| -> Result<(NativeFormat, Option<u8>), SessionError> {
            let mut format = NativeFormat::new().map_err(|e| codec_error(kind, e))?;
            format
                .set_string("mime", mime)
                .map_err(|e| codec_error(kind, e))?;
            if kind == TrackKind::Video {
                if track.width <= 0 || track.height <= 0 {
                    return Err(SessionError::UnsupportedVideo(
                        "missing video dimensions".into(),
                    ));
                }
                format
                    .set_i32("width", track.width)
                    .map_err(|e| codec_error(kind, e))?;
                format
                    .set_i32("height", track.height)
                    .map_err(|e| codec_error(kind, e))?;
                let transfer = match track.color_transfer {
                    1 | 6 | 13 | 14 | 15 => 3,
                    16 => 6,
                    18 => 7,
                    _ => 0,
                };
                let standard = if track.color_primaries == 9 || matches!(track.color_space, 9 | 10)
                {
                    6
                } else {
                    match track.color_primaries {
                        1 => 1,
                        5 => 2,
                        6 => 4,
                        _ => 0,
                    }
                };
                for (key, value) in [
                    ("color-transfer", transfer),
                    ("color-standard", standard),
                    (
                        "color-range",
                        match track.color_range {
                            1 => 2,
                            2 => 1,
                            _ => 0,
                        },
                    ),
                ] {
                    if value != 0 {
                        format
                            .set_i32(key, value)
                            .map_err(|e| codec_error(kind, e))?;
                    }
                }
                if let Some(bytes) = descriptor {
                    format
                        .set_buffer("hdr-static-info", &bytes)
                        .map_err(|e| codec_error(kind, e))?;
                }
                if mime == "video/dolby-vision" {
                    let Some(v) = dv else {
                        return Err(SessionError::UnsupportedVideo(
                            "Dolby Vision track metadata is incomplete".into(),
                        ));
                    };
                    let profile = match v.profile {
                        5 => 32,
                        7 => 128,
                        8 => 256,
                        _ => {
                            return Err(SessionError::UnsupportedVideo(
                                "unsupported Dolby Vision profile".into(),
                            ));
                        }
                    };
                    if v.level == 0 || v.level > 31 {
                        return Err(SessionError::UnsupportedVideo(
                            "invalid Dolby Vision level".into(),
                        ));
                    }
                    format
                        .set_i32("profile", profile)
                        .map_err(|e| codec_error(kind, e))?;
                    format
                        .set_i32("level", 1 << (v.level - 1))
                        .map_err(|e| codec_error(kind, e))?;
                }
            } else {
                if track.sample_rate <= 0 || track.channels <= 0 {
                    return Err(SessionError::UnsupportedAudio(
                        "missing audio specification".into(),
                    ));
                }
                format
                    .set_i32("sample-rate", track.sample_rate)
                    .map_err(|e| codec_error(kind, e))?;
                format
                    .set_i32("channel-count", track.channels)
                    .map_err(|e| codec_error(kind, e))?;
            }
            let width = if adts {
                format
                    .set_i32("is-adts", 1)
                    .map_err(|e| codec_error(kind, e))?;
                None
            } else {
                format
                    .set_codec_initialization(mime, &track.extradata)
                    .map_err(|e| codec_error(kind, e))?
            };
            Ok((format, width))
        };
        let mime = if dv.is_some() {
            "video/dolby-vision"
        } else {
            base_mime
        };
        let (format, nal_length_bytes) = build(mime)?;
        let base_format = if base_allowed {
            Some(build(base_mime)?.0)
        } else {
            None
        };
        Ok(Selected {
            info: TrackInfo {
                index: track.index,
                kind,
                mime: mime.into(),
                duration_us: None,
                width: u32::try_from(track.width).ok().filter(|w| *w > 0),
                height: u32::try_from(track.height).ok().filter(|h| *h > 0),
            },
            format,
            base_format,
            nal_length_bytes,
            strip_dolby: false,
            adts,
        })
    }

    fn codec_error(kind: TrackKind, error: crate::codec::CodecError) -> SessionError {
        SessionError::Codec { kind, error }
    }
    fn extract_error(error: crate::extractor::android::ExtractorError) -> SessionError {
        SessionError::Extractor(format!("{error:?}"))
    }
    fn select(
        extractor: &mut DemuxBackend,
        choice: TrackSelection,
        kind: TrackKind,
    ) -> Result<Option<Selected>, SessionError> {
        if let DemuxBackend::Ffmpeg(demux) = extractor {
            if choice == TrackSelection::Disabled {
                return Ok(None);
            }
            for track in demux.tracks() {
                if matches!(choice, TrackSelection::Index(index) if index != track.index) {
                    continue;
                }
                let matches = match kind {
                    TrackKind::Video => track.kind == ffmpeg::TrackKind::Video,
                    TrackKind::Audio => track.kind == ffmpeg::TrackKind::Audio,
                    TrackKind::Subtitle => track.kind == ffmpeg::TrackKind::Subtitle,
                };
                if !matches {
                    if matches!(choice, TrackSelection::Index(_)) {
                        return Err(SessionError::InvalidTrack {
                            kind,
                            index: track.index,
                        });
                    }
                    continue;
                }
                let mut selected = ffmpeg_format(track)?;
                selected.info.duration_us = demux.duration_us();
                return Ok(Some(selected));
            }
            return if let TrackSelection::Index(index) = choice {
                Err(SessionError::InvalidTrack { kind, index })
            } else {
                Ok(None)
            };
        }
        let DemuxBackend::Ndk(extractor) = extractor else {
            return Err(SessionError::InvalidState);
        };

        if choice == TrackSelection::Disabled {
            return Ok(None);
        }
        if kind == TrackKind::Subtitle {
            return Err(SessionError::InvalidTrack { kind, index: 0 });
        }
        let prefix = if kind == TrackKind::Video {
            "video/"
        } else {
            "audio/"
        };
        for index in 0..extractor.track_count() {
            if matches!(choice, TrackSelection::Index(wanted) if wanted != index) {
                continue;
            }
            let format = extractor.track_format(index).map_err(extract_error)?;
            let mime = format
                .get_string("mime")
                .map_err(|e| codec_error(kind, e))?
                .unwrap_or_default();
            if !mime.starts_with(prefix) {
                if matches!(choice, TrackSelection::Index(_)) {
                    return Err(SessionError::InvalidTrack { kind, index });
                }
                continue;
            }
            let duration_us = format
                .get_i64("durationUs")
                .map_err(|e| codec_error(kind, e))?
                .filter(|v| *v >= 0);
            extractor.select_track(index).map_err(extract_error)?;
            return Ok(Some(Selected {
                info: TrackInfo {
                    index,
                    kind,
                    mime,
                    duration_us,
                    width: format
                        .get_i32("width")
                        .map_err(|e| codec_error(kind, e))?
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|v| *v > 0),
                    height: format
                        .get_i32("height")
                        .map_err(|e| codec_error(kind, e))?
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|v| *v > 0),
                },
                format,
                base_format: None,
                nal_length_bytes: None,
                strip_dolby: false,
                adts: false,
            }));
        }
        if let TrackSelection::Index(index) = choice {
            return Err(SessionError::InvalidTrack { kind, index });
        }
        Ok(None)
    }

    fn select_embedded_subtitle(
        extractor: &DemuxBackend,
        choice: TrackSelection,
    ) -> Result<Option<TrackInfo>, SessionError> {
        if choice == TrackSelection::Disabled {
            return Ok(None);
        }
        let DemuxBackend::Ffmpeg(demux) = extractor else {
            if let TrackSelection::Index(index) = choice {
                return Err(SessionError::InvalidTrack {
                    kind: TrackKind::Subtitle,
                    index,
                });
            }
            return Ok(None);
        };
        for track in demux.tracks() {
            if !matches!(track.kind, ffmpeg::TrackKind::Subtitle)
                || matches!(choice, TrackSelection::Index(index) if index != track.index)
            {
                continue;
            }
            return Ok(Some(TrackInfo {
                index: track.index,
                kind: TrackKind::Subtitle,
                mime: track.mime.unwrap_or("text/plain").into(),
                duration_us: demux.duration_us(),
                width: None,
                height: None,
            }));
        }
        if let TrackSelection::Index(index) = choice {
            Err(SessionError::InvalidTrack {
                kind: TrackKind::Subtitle,
                index,
            })
        } else {
            Ok(None)
        }
    }

    fn embedded_subtitle_text(bytes: &[u8], mime: &str) -> Option<String> {
        if bytes.is_empty() || bytes.len() > 16 * 1024 || mime.contains("pgs") {
            return None;
        }
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        if text.starts_with("Dialogue:") {
            // ASS packets contain nine comma-delimited style fields before
            // the dialogue text. Keep commas in the actual subtitle body.
            let mut commas = 0;
            let mut split = None;
            for (index, byte) in text.bytes().enumerate() {
                if byte == b',' {
                    commas += 1;
                    if commas == 9 {
                        split = Some(index + 1);
                        break;
                    }
                }
            }
            text = split.and_then(|at| text.get(at..)).unwrap_or("").into();
        }
        let text: String = text
            .chars()
            .filter(|character| !matches!(character, '\0' | '\r'))
            .collect();
        let text = text.trim_matches(['\n', ' ', '\t']).trim();
        if text.is_empty()
            || text
                .chars()
                .any(|character| character.is_control() && character != '\n' && character != '\t')
        {
            return None;
        }
        Some(text.chars().take(4096).collect())
    }

    fn demux(
        mut extractor: DemuxBackend,
        window: Option<VideoWindow>,
        config: SessionConfig,
        shared: &Arc<Shared>,
    ) -> Result<(), SessionError> {
        if shared.should_stop() {
            return Err(SessionError::InvalidState);
        }
        // Capture the session generation before publishing discovery results.
        // A source replacement may otherwise leave an already queued track
        // picker event attached to the next player scene.
        let generation = lock(&shared.control).generation;
        if let DemuxBackend::Ffmpeg(demux) = &extractor {
            let tracks = demux
                .tracks()
                .iter()
                .filter_map(|track| {
                    let kind = match track.kind {
                        ffmpeg::TrackKind::Video => TrackKind::Video,
                        ffmpeg::TrackKind::Audio => TrackKind::Audio,
                        ffmpeg::TrackKind::Subtitle => TrackKind::Subtitle,
                        ffmpeg::TrackKind::Other => return None,
                    };
                    Some(TrackInfo {
                        index: track.index,
                        kind,
                        mime: track.mime.unwrap_or("application/octet-stream").into(),
                        duration_us: demux.duration_us(),
                        width: u32::try_from(track.width).ok().filter(|v| *v > 0),
                        height: u32::try_from(track.height).ok().filter(|v| *v > 0),
                    })
                })
                .collect();
            shared.event(SessionEvent::EmbeddedTracks { generation, tracks });
        }
        let video = select(&mut extractor, config.video, TrackKind::Video)?;
        let audio = select(&mut extractor, config.audio, TrackKind::Audio)?;
        let subtitle = select_embedded_subtitle(&extractor, config.subtitle)?;
        if video.is_none() && audio.is_none() {
            return Err(SessionError::NoTracks);
        }
        if video.is_some() && window.is_none() {
            return Err(SessionError::MissingVideoWindow);
        }
        let video_info = video.as_ref().map(|s| s.info.clone());
        let audio_info = audio.as_ref().map(|s| s.info.clone());
        let subtitle_info = subtitle.clone();
        let mut ffmpeg_configs = Vec::new();
        if let DemuxBackend::Ffmpeg(demux) = &mut extractor {
            let indices: Vec<_> = video_info
                .iter()
                .chain(audio_info.iter())
                .chain(subtitle_info.iter())
                .map(|v| v.index)
                .collect();
            demux.select_tracks(&indices).map_err(ffmpeg_error)?;
            ffmpeg_configs.extend(
                demux
                    .tracks()
                    .iter()
                    .filter(|t| {
                        indices.contains(&t.index) && !matches!(t.kind, ffmpeg::TrackKind::Subtitle)
                    })
                    .cloned(),
            );
        }
        let video_queue = if video.is_some() {
            Some(PacketQueue::new(config.video_budget)?)
        } else {
            None
        };
        let audio_queue = if audio.is_some() {
            Some(PacketQueue::new(config.audio_budget)?)
        } else {
            None
        };
        let mut workers = Vec::with_capacity(2);
        // All cleanup paths after spawning pass through the closure and join.
        let outcome = (|| -> Result<(), SessionError> {
            for (selected, queue, surface) in [
                (video, video_queue.clone(), window),
                (audio, audio_queue.clone(), None),
            ] {
                if let (Some(selected), Some(queue)) = (selected, queue) {
                    let worker = Arc::clone(shared);
                    let name = if selected.info.kind == TrackKind::Video {
                        "tvbox-native-video"
                    } else {
                        "tvbox-native-audio"
                    };
                    workers.push(
                        thread::Builder::new()
                            .name(name.into())
                            .spawn(move || {
                                if let Err(error) = decode(selected, queue, surface, &worker) {
                                    worker.failed(error);
                                }
                            })
                            .map_err(|e| SessionError::Thread(e.to_string()))?,
                    );
                }
            }
            let mut generation = 0;
            let mut eof = false;
            let mut ffmpeg_pending: Option<(TrackKind, Vec<u8>, ffmpeg::PacketInfo)> = None;
            let mut ffmpeg_reset_configs = Vec::with_capacity(2);
            let mut ffmpeg_clock_anchored = false;
            while !shared.should_stop() {
                let c = shared.snapshot();
                if generation != c.generation {
                    if let Some(q) = &video_queue {
                        q.clear();
                    }
                    if let Some(q) = &audio_queue {
                        q.clear();
                    }
                    if let Some((origin, storage, _)) = ffmpeg_pending.take() {
                        let queue = if origin == TrackKind::Video {
                            video_queue.as_ref()
                        } else {
                            audio_queue.as_ref()
                        };
                        if let Some(queue) = queue {
                            queue.recycle(storage);
                        }
                    }
                    extractor.seek(c.target_us, generation == 0 && !c.seek_pending)?;
                    if generation != 0 || c.seek_pending {
                        ffmpeg_clock_anchored = true;
                        ffmpeg_reset_configs.clear();
                        ffmpeg_reset_configs.extend(ffmpeg_configs.iter().map(|track| track.index));
                    }
                    generation = c.generation;
                    eof = false;
                    shared.demux_ack.store(generation, Ordering::Release);
                }
                let ready = (video_queue.is_none() || shared.video_ready.load(Ordering::Acquire))
                    && (audio_queue.is_none() || shared.audio_ready.load(Ordering::Acquire));
                let acknowledged = (video_queue.is_none()
                    || shared.video_ack.load(Ordering::Acquire) == generation)
                    && (audio_queue.is_none()
                        || shared.audio_ack.load(Ordering::Acquire) == generation);
                if !ready || !acknowledged {
                    thread::sleep(POLL);
                    continue;
                }
                {
                    let mut live = lock(&shared.control);
                    if live.generation != generation {
                        continue;
                    }
                    let first_ready = !live.prepared;
                    let seek_complete = live.seek_pending;
                    if first_ready || seek_complete {
                        live.owners_ready(Instant::now());
                        if first_ready {
                            shared.event(SessionEvent::Prepared {
                                video: video_info.clone(),
                                audio: audio_info.clone(),
                            });
                        }
                        if seek_complete {
                            shared.event(SessionEvent::SeekCompleted {
                                generation,
                                position_us: live.target_us,
                            });
                        }
                        shared.event(SessionEvent::StateChanged {
                            generation,
                            state: live.state,
                        });
                    }
                    if !live.wants_play {
                        drop(live);
                        thread::sleep(POLL);
                        continue;
                    }
                }
                if eof {
                    let ended = (video_queue.is_none()
                        || shared.video_eos.load(Ordering::Acquire) == generation)
                        && (audio_queue.is_none()
                            || shared.audio_eos.load(Ordering::Acquire) == generation);
                    if ended {
                        let mut live = lock(&shared.control);
                        if live.generation == generation && live.state != SessionState::Ended {
                            live.state = SessionState::Ended;
                            live.wants_play = false;
                            live.clock.set_running(false, Instant::now());
                            shared.event(SessionEvent::Ended { generation });
                            shared.event(SessionEvent::StateChanged {
                                generation,
                                state: live.state,
                            });
                        }
                    }
                    thread::sleep(POLL);
                    continue;
                }
                if let DemuxBackend::Ffmpeg(demux) = &mut extractor {
                    if ffmpeg_pending.is_none() {
                        let (origin, source_queue) = match (&video_queue, &audio_queue) {
                            (Some(video), Some(audio)) if audio.limit > video.limit => {
                                (TrackKind::Audio, audio)
                            }
                            (Some(video), _) => (TrackKind::Video, video),
                            (None, Some(audio)) => (TrackKind::Audio, audio),
                            _ => {
                                return Err(SessionError::Extractor(
                                    "no selected audio or video track".into(),
                                ));
                            }
                        };
                        let Some(mut storage) = source_queue.take_storage() else {
                            thread::sleep(POLL);
                            continue;
                        };
                        match demux.read_packet_into(&mut storage) {
                            Ok(Some(info)) => {
                                shared
                                    .network_bytes
                                    .fetch_add(info.size as u64, Ordering::Relaxed);
                                ffmpeg_pending = Some((origin, storage, info));
                            }
                            Ok(None) => {
                                source_queue.recycle(storage);
                                eof = true;
                                if let Some(q) = &video_queue {
                                    q.mark_eos(generation);
                                }
                                if let Some(q) = &audio_queue {
                                    q.mark_eos(generation);
                                }
                                continue;
                            }
                            Err(ffmpeg::DemuxError::PacketTooLarge { required, .. }) => {
                                source_queue.recycle(storage);
                                return Err(SessionError::PacketTooLarge {
                                    kind: origin,
                                    required,
                                    limit: source_queue.limit,
                                });
                            }
                            Err(error) => {
                                source_queue.recycle(storage);
                                return Err(ffmpeg_error(error));
                            }
                        }
                    }
                    let Some((origin, _, info)) = ffmpeg_pending.as_ref() else {
                        continue;
                    };
                    let target = if video_info.as_ref().is_some_and(|t| t.index == info.track) {
                        Some(TrackKind::Video)
                    } else if audio_info.as_ref().is_some_and(|t| t.index == info.track) {
                        Some(TrackKind::Audio)
                    } else if subtitle_info
                        .as_ref()
                        .is_some_and(|t| t.index == info.track)
                    {
                        Some(TrackKind::Subtitle)
                    } else {
                        None
                    };
                    let source_queue = if *origin == TrackKind::Video {
                        video_queue.as_ref().ok_or_else(|| {
                            SessionError::Extractor("video packet has no selected queue".into())
                        })?
                    } else {
                        audio_queue.as_ref().ok_or_else(|| {
                            SessionError::Extractor("audio packet has no selected queue".into())
                        })?
                    };
                    let Some(kind) = target else {
                        if let Some((_, storage, _)) = ffmpeg_pending.take() {
                            source_queue.recycle(storage);
                        }
                        continue;
                    };
                    if kind == TrackKind::Subtitle {
                        let Some((_, storage, packet)) = ffmpeg_pending.take() else {
                            return Err(SessionError::InvalidState);
                        };
                        let pts_us = packet.pts_us.or(packet.dts_us).unwrap_or(0);
                        let mime = subtitle_info
                            .as_ref()
                            .filter(|track| track.index == packet.track)
                            .map(|track| track.mime.as_str())
                            .unwrap_or("text/plain");
                        if let Some(text) = embedded_subtitle_text(&storage[..packet.size], mime) {
                            shared.event(SessionEvent::EmbeddedSubtitle {
                                generation,
                                track: packet.track,
                                pts_us,
                                duration_us: packet.duration_us.max(1_000),
                                text,
                            });
                        }
                        source_queue.recycle(storage);
                        continue;
                    }
                    let queue = if kind == TrackKind::Video {
                        video_queue.as_ref().ok_or_else(|| {
                            SessionError::Extractor("video packet has no selected queue".into())
                        })?
                    } else {
                        audio_queue.as_ref().ok_or_else(|| {
                            SessionError::Extractor("audio packet has no selected queue".into())
                        })?
                    };
                    if info.size > queue.limit {
                        let required = info.size;
                        if let Some((_, storage, _)) = ffmpeg_pending.take() {
                            source_queue.recycle(storage);
                        }
                        return Err(SessionError::PacketTooLarge {
                            kind,
                            required,
                            limit: queue.limit,
                        });
                    }
                    let replacement = if kind != *origin {
                        match queue.take_storage() {
                            Some(storage) => Some(storage),
                            None => {
                                thread::sleep(POLL);
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let Some((_, mut storage, info)) = ffmpeg_pending.take() else {
                        return Err(SessionError::InvalidState);
                    };
                    if let Some(mut target_storage) = replacement {
                        target_storage[..info.size].copy_from_slice(&storage[..info.size]);
                        source_queue.recycle(storage);
                        storage = target_storage;
                    }
                    if info.flags & 2 != 0 {
                        queue.recycle(storage);
                        return Err(SessionError::Extractor(
                            "FFmpeg reported corrupt packet".into(),
                        ));
                    }
                    let pts_us = match info.pts_us.or(info.dts_us) {
                        Some(pts) => pts,
                        None => {
                            queue.recycle(storage);
                            return Err(SessionError::InvalidTimestamp);
                        }
                    };
                    if !ffmpeg_clock_anchored {
                        let mut live = lock(&shared.control);
                        if live.generation == generation && !shared.should_stop() {
                            // Live transport timestamps need not start at zero.
                            // Anchor to actual first selected PTS, never wall time.
                            live.clock.seek(pts_us.max(0), Instant::now());
                            ffmpeg_clock_anchored = true;
                        }
                    }
                    let Some(cached) = ffmpeg_configs.iter_mut().find(|t| t.index == info.track)
                    else {
                        queue.recycle(storage);
                        return Err(SessionError::Extractor(
                            "FFmpeg packet has no matching track configuration".into(),
                        ));
                    };
                    let before = (
                        static_descriptor(&cached.metadata)?,
                        dv_key(&cached.metadata),
                    );
                    let mut changed = false;
                    if let Some(extra) = info.new_extradata {
                        if extra != cached.extradata {
                            cached.extradata = extra;
                            changed = true;
                        }
                    }
                    if info.metadata.mastering_display.is_some() {
                        cached.metadata.mastering_display = info.metadata.mastering_display;
                    }
                    if info.metadata.content_light.is_some() {
                        cached.metadata.content_light = info.metadata.content_light;
                    }
                    if info.metadata.dolby_vision.is_some() {
                        cached.metadata.dolby_vision = info.metadata.dolby_vision;
                    }
                    changed |= before
                        != (
                            static_descriptor(&cached.metadata)?,
                            dv_key(&cached.metadata),
                        );
                    if let Some(index) = ffmpeg_reset_configs
                        .iter()
                        .position(|track| *track == info.track)
                    {
                        ffmpeg_reset_configs.remove(index);
                        changed = true;
                    }
                    let config = if changed {
                        Some(ffmpeg_format(cached)?)
                    } else {
                        None
                    };
                    if shared.current(generation) {
                        queue.push(Packet {
                            generation,
                            pts_us,
                            flags: (info.flags as u32) & 1,
                            len: info.size,
                            storage,
                            config,
                            prepared: false,
                            discard: info.flags & 4 != 0,
                        });
                    } else {
                        queue.recycle(storage);
                    }
                    continue;
                }
                let DemuxBackend::Ndk(extractor) = &mut extractor else {
                    return Err(SessionError::InvalidState);
                };
                let Some(track) = extractor.sample_track() else {
                    eof = true;
                    if let Some(q) = &video_queue {
                        q.mark_eos(generation);
                    }
                    if let Some(q) = &audio_queue {
                        q.mark_eos(generation);
                    }
                    continue;
                };
                let (kind, queue) = if video_info.as_ref().is_some_and(|v| v.index == track) {
                    let Some(queue) = video_queue.as_ref() else {
                        return Err(SessionError::Extractor(
                            "video packet has no selected queue".into(),
                        ));
                    };
                    (TrackKind::Video, queue)
                } else if audio_info.as_ref().is_some_and(|a| a.index == track) {
                    let Some(queue) = audio_queue.as_ref() else {
                        return Err(SessionError::Extractor(
                            "audio packet has no selected queue".into(),
                        ));
                    };
                    (TrackKind::Audio, queue)
                } else {
                    return Err(SessionError::Extractor(
                        "extractor returned an unselected track".into(),
                    ));
                };
                let Some(mut storage) = queue.take_storage() else {
                    thread::sleep(POLL);
                    continue;
                };
                let pts_us = extractor.sample_time_us();
                let flags = extractor.sample_flags();
                if pts_us < 0 {
                    queue.recycle(storage);
                    return Err(SessionError::InvalidTimestamp);
                }
                if flags & 2 != 0 {
                    queue.recycle(storage);
                    return Err(SessionError::EncryptedSample);
                }
                let read = extractor.read_sample(&mut storage);
                let len = match read {
                    Ok(Some(len)) => len,
                    Ok(None) => {
                        queue.recycle(storage);
                        return Err(SessionError::Extractor(
                            "sample disappeared before read".into(),
                        ));
                    }
                    Err(crate::extractor::android::ExtractorError::SampleTooLarge {
                        required,
                        ..
                    }) => {
                        queue.recycle(storage);
                        return Err(SessionError::PacketTooLarge {
                            kind,
                            required,
                            limit: queue.limit,
                        });
                    }
                    Err(error) => {
                        queue.recycle(storage);
                        return Err(extract_error(error));
                    }
                };
                shared
                    .network_bytes
                    .fetch_add(len as u64, Ordering::Relaxed);
                // Extractor's partial flag (4) is codec's PARTIAL_FRAME (8).
                let codec_flags = (flags & 1) | if flags & 4 != 0 { 8 } else { 0 };
                if shared.current(generation) {
                    queue.push(Packet {
                        generation,
                        pts_us,
                        flags: codec_flags,
                        len,
                        storage,
                        config: None,
                        prepared: false,
                        discard: false,
                    });
                } else {
                    queue.recycle(storage);
                }
                extractor.advance();
            }
            Ok(())
        })();
        if let Err(error) = &outcome {
            shared.failed(error.clone());
        }
        shared.cancel.store(true, Ordering::Release);
        for worker in workers {
            if worker.join().is_err() {
                shared.event(SessionEvent::Error(SessionError::Thread(
                    "decoder owner panicked".into(),
                )));
            }
        }
        // Extractor and its File drop on this thread; Released is sent afterwards.
        outcome
    }

    #[derive(Default)]
    struct HdrColor {
        transfer: i32,
        static_info: Vec<u8>,
        plus: Vec<u8>,
        dv: Option<(u8, u8)>,
    }
    impl HdrColor {
        fn read(format: &NativeFormat, native_dv_decoder: bool) -> Result<Self, SessionError> {
            let kind = TrackKind::Video;
            let transfer = format
                .get_i32("color-transfer")
                .map_err(|e| codec_error(kind, e))?
                .unwrap_or(0);
            let static_info = format
                .get_buffer("hdr-static-info", 25)
                .map_err(|e| codec_error(kind, e))?
                .unwrap_or_default();
            let plus = format
                .get_buffer("hdr10-plus-info", 4096)
                .map_err(|e| codec_error(kind, e))?
                .unwrap_or_default();
            let mime = format
                .get_string("mime")
                .map_err(|e| codec_error(kind, e))?;
            let dv = if native_dv_decoder && mime.as_deref() == Some("video/dolby-vision") {
                let profile = format
                    .get_i32("profile")
                    .map_err(|e| codec_error(kind, e))?;
                let level = format.get_i32("level").map_err(|e| codec_error(kind, e))?;
                // Android CodecProfileLevel constants are bit masks, not profile numbers.
                let profile = match profile {
                    Some(32) => Some(5),
                    Some(128) => Some(7),
                    Some(256) => Some(8),
                    _ => None,
                };
                profile.zip(
                    level
                        .filter(|l| *l > 0 && (*l as u32).is_power_of_two())
                        .map(|l| l.trailing_zeros() as u8 + 1),
                )
            } else {
                None
            };
            Ok(Self {
                transfer,
                static_info,
                plus,
                dv,
            })
        }
        fn color(&self) -> Color<'_> {
            Color {
                transfer: self.transfer,
                static_info: &self.static_info,
                plus: &self.plus,
            }
        }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct DecodedPcm {
        rate: i32,
        channels: i32,
        encoding: i32,
        sample_bytes: usize,
        layout: PcmLayout,
    }
    fn pcm_format(format: &NativeFormat) -> Result<DecodedPcm, SessionError> {
        let get = |key| {
            format
                .get_i32(key)
                .map_err(|e| codec_error(TrackKind::Audio, e))
        };
        if format
            .get_string("mime")
            .map_err(|e| codec_error(TrackKind::Audio, e))?
            .as_deref()
            != Some("audio/raw")
        {
            return Err(SessionError::UnsupportedAudio(
                "decoder output is not audio/raw PCM".into(),
            ));
        }
        let rate = get("sample-rate")?.ok_or(SessionError::InvalidPcm)?;
        let channels = get("channel-count")?.ok_or(SessionError::InvalidPcm)?;
        let encoding = get("pcm-encoding")?.unwrap_or(2); // NDK default is PCM16.
        let sample_bytes = match encoding {
            2 => 2,
            4 => 4,
            other => return Err(SessionError::UnsupportedPcm(other)),
        };
        if !(8_000..=192_000).contains(&rate) || !(1..=8).contains(&channels) {
            return Err(SessionError::InvalidPcm);
        }
        let layout = PcmLayout::new(channels, get("channel-mask")?)?;
        Ok(DecodedPcm {
            rate,
            channels,
            encoding,
            sample_bytes,
            layout,
        })
    }
    fn set_dataspace_native(pointer: *mut c_void, space: i32) -> Result<i32, SessionError> {
        if unsafe { crate::output::android::tvbox_hdr_set_window(pointer, space) } {
            return Ok(space);
        }
        // A vendor may reject an HDR dataspace even though MediaCodec can
        // decode the stream. Keep playback alive and use the SDR producer
        // setting that tvbox_hdr_set_window already attempted as its fallback.
        // Dataspace negotiation is an output hint and must not turn a playable
        // stream into a failed session.
        Ok(crate::output::BT709)
    }
    fn set_dataspace(window: &VideoWindow, space: i32) -> Result<i32, SessionError> {
        window.with_native(|pointer| set_dataspace_native(pointer, space))
    }
    // Poll while retaining an output lease on its decoder owner. Never flush
    // here: returning first drops/releases that lease, then the owner flushes.
    fn await_presentation(
        shared: &Shared,
        generation: u64,
        pts_us: i64,
        audio: &mut Option<NativeAudio>,
    ) -> Result<bool, SessionError> {
        loop {
            if shared.should_stop() {
                return Ok(false);
            }
            let c = shared.snapshot();
            if c.generation != generation {
                return Ok(false);
            }
            if !c.clock.running {
                if let Some(audio) = audio.as_mut() {
                    audio.pause(2_000_000).map_err(SessionError::Audio)?;
                }
                thread::sleep(POLL);
                continue;
            }
            if let Some(audio) = audio.as_mut().filter(|a| !a.is_started()) {
                let live = lock(&shared.control);
                if live.generation != generation || shared.should_stop() {
                    return Ok(false);
                }
                if !live.clock.running {
                    drop(live);
                    continue;
                }
                // Finish an asynchronous pause before requesting resume. The
                // same generation gate also prevents restarting an old sink.
                if !audio.pause(2_000_000).map_err(SessionError::Audio)? {
                    drop(live);
                    thread::sleep(POLL);
                    continue;
                }
                audio.start().map_err(SessionError::Audio)?;
            }
            let wait_us = pts_us.saturating_sub(c.clock.position(Instant::now()));
            if wait_us <= 0 {
                return Ok(true);
            }
            thread::sleep(Duration::from_micros((wait_us as u64).min(2_000)));
        }
    }

    fn drain_audio(
        shared: &Shared,
        generation: u64,
        audio: &mut Option<NativeAudio>,
    ) -> Result<bool, SessionError> {
        let start_us = shared.snapshot().clock.position(Instant::now());
        loop {
            if !shared.current(generation) {
                return Ok(false);
            }
            let pending = match audio.as_ref() {
                Some(audio) => audio.pending_frames().map_err(SessionError::Audio)?,
                None => 0,
            };
            if pending == 0 {
                return Ok(true);
            }
            if !await_presentation(shared, generation, 0, audio)? {
                return Ok(false);
            }
            let c = shared.snapshot();
            if c.clock.position(Instant::now()).saturating_sub(start_us) > EOS_TIMEOUT_US {
                return Err(SessionError::AudioDrainTimeout);
            }
            thread::sleep(POLL);
        }
    }

    fn create_native(
        selected: &mut Selected,
        window: Option<&VideoWindow>,
        shared: &Shared,
    ) -> Result<NativeDecoder, SessionError> {
        let kind = selected.info.kind;
        let attempt = (|| {
            let mut decoder = NativeDecoder::create_by_mime(&selected.info.mime).map_err(|_| {
                SessionError::CodecUnavailable {
                    kind,
                    mime: selected.info.mime.clone(),
                }
            })?;
            if let Some(window) = window {
                window.with_native(|pointer| {
                    if shared.should_stop() {
                        return Err(SessionError::VideoWindowRevoked);
                    }
                    unsafe { decoder.configure(&selected.format, pointer) }
                        .map_err(|e| codec_error(kind, e))?;
                    if kind == TrackKind::Video {
                        decoder
                            .set_video_scaling_mode(shared.video_scaling_mode)
                            .map_err(|e| codec_error(kind, e))?;
                    }
                    if shared.should_stop() {
                        return Err(SessionError::VideoWindowRevoked);
                    }
                    decoder.start().map_err(|e| codec_error(kind, e))
                })?;
            } else {
                decoder
                    .configure_audio(&selected.format)
                    .map_err(|e| codec_error(kind, e))?;
                decoder.start().map_err(|e| codec_error(kind, e))?;
            }
            Ok(decoder)
        })();
        match attempt {
            Ok(decoder) => Ok(decoder),
            Err(_error) if !shared.should_stop() && selected.base_format.is_some() => {
                let Some(base_format) = selected.base_format.take() else {
                    return Err(SessionError::InvalidState);
                };
                selected.format = base_format;
                selected.info.mime = "video/hevc".into();
                selected.strip_dolby = true;
                create_native(selected, window, shared)
            }
            Err(error) => Err(error),
        }
    }
    fn decode(
        mut selected: Selected,
        queue: Arc<PacketQueue>,
        window: Option<VideoWindow>,
        shared: &Arc<Shared>,
    ) -> Result<(), SessionError> {
        let kind = selected.info.kind;
        let err = |e| codec_error(kind, e);
        if kind == TrackKind::Audio && selected.info.mime == "audio/raw" {
            return Err(SessionError::UnsupportedAudio(
                "raw extractor tracks require a separate PCM demux path".into(),
            ));
        }
        if shared.should_stop() {
            return Err(SessionError::InvalidState);
        }
        if kind == TrackKind::Video && window.is_none() {
            return Err(SessionError::VideoWindowRevoked);
        }
        // Declared before decoder: every early-return/panic deletes the codec
        // before this guard can acknowledge/release its producer reference.
        let _window_owner = window.as_ref().map(VideoWindow::begin_owner).transpose()?;
        let mut decoder = Some(create_native(&mut selected, window.as_ref(), shared)?);
        let mut native_dv = selected.info.mime == "video/dolby-vision";
        let mut input_hdr = if kind == TrackKind::Video {
            HdrColor::read(&selected.format, native_dv)?
        } else {
            HdrColor::default()
        };
        shared.event(SessionEvent::DecoderSelected {
            generation: shared.snapshot().generation,
            kind,
            mime: selected.info.mime.clone(),
            dolby_base_fallback: selected.strip_dolby,
        });
        let ready = if kind == TrackKind::Video {
            &shared.video_ready
        } else {
            &shared.audio_ready
        };
        let ack = if kind == TrackKind::Video {
            &shared.video_ack
        } else {
            &shared.audio_ack
        };
        let eos_ack = if kind == TrackKind::Video {
            &shared.video_eos
        } else {
            &shared.audio_eos
        };
        ready.store(true, Ordering::Release);
        let mut generation = 0;
        let mut pending: Option<Packet> = None;
        let mut input_eos = false;
        let mut output_eos = false;
        let mut eos_progress_us = 0;
        let mut output_hdr: Option<HdrColor> = None;
        let mut last_hdr: Option<(u32, i32)> = None;
        let mut pcm: Option<DecodedPcm> = None;
        let mut audio: Option<NativeAudio> = None;
        let mut stereo = vec![0_i16; PCM_CHUNK_FRAMES * 2];
        // Reuse a bounded scratch buffer when applying playback speed to PCM.
        let mut scaled_stereo = vec![0_i16; PCM_CHUNK_FRAMES * 8];
        let mut normalized = vec![0_u8; PCM_CHUNK_FRAMES * 8 * 4];
        let mut reconfiguration: Option<Selected> = None;
        let mut discard_pts = VecDeque::with_capacity(128);
        let result = (|| -> Result<(), SessionError> {
            while !shared.should_stop() {
                let c = shared.snapshot();
                let now = Instant::now();
                if generation != c.generation {
                    if let Some(p) = pending.take() {
                        queue.recycle(p.storage);
                    }
                    // No output lease survives the end of its match arm below.
                    let Some(decoder_ref) = decoder.as_mut() else {
                        return Err(SessionError::InvalidState);
                    };
                    decoder_ref.flush().map_err(err)?;
                    reconfiguration = None;
                    discard_pts.clear();
                    audio.take(); // Close drops all pre-seek AAudio queued PCM.
                    output_hdr = None;
                    last_hdr = None;
                    pcm = None;
                    input_eos = false;
                    output_eos = false;
                    eos_progress_us = c.clock.position(Instant::now());
                    generation = c.generation;
                    if let Some(window) = &window {
                        let live = lock(&shared.control);
                        if live.generation != generation {
                            continue;
                        }
                        set_dataspace(window, crate::output::BT709)?;
                        shared.event(SessionEvent::Hdr {
                            generation,
                            decision: None,
                            dataspace: crate::output::BT709,
                        });
                    }
                    eos_ack.store(0, Ordering::Release);
                    ack.store(generation, Ordering::Release);
                }
                if shared.demux_ack.load(Ordering::Acquire) != generation || !c.clock.running {
                    if let Some(audio) = audio.as_mut() {
                        audio.pause(2_000_000).map_err(SessionError::Audio)?;
                    }
                    thread::sleep(POLL);
                    continue;
                }
                if output_eos {
                    thread::sleep(POLL);
                    continue;
                }
                if input_eos
                    && c.clock.position(now).saturating_sub(eos_progress_us) > EOS_TIMEOUT_US
                {
                    return Err(SessionError::DecoderEosTimeout(kind));
                }
                if !input_eos {
                    if pending.is_none() {
                        pending = queue.pop();
                    }
                    if pending.as_ref().is_some_and(|p| p.generation != generation) {
                        if let Some(packet) = pending.take() {
                            queue.recycle(packet.storage);
                        }
                        continue;
                    }
                    if reconfiguration.is_none() {
                        reconfiguration = pending.as_mut().and_then(|packet| packet.config.take());
                    }
                    if reconfiguration.is_some() {
                        let Some(decoder_ref) = decoder.as_mut() else {
                            return Err(SessionError::InvalidState);
                        };
                        if decoder_ref
                            .queue_input(&[], c.target_us as u64, EOS, 0)
                            .map_err(err)?
                        {
                            input_eos = true;
                            eos_progress_us = c.clock.position(Instant::now());
                        }
                    } else if let Some(packet) = &mut pending {
                        if !packet.prepared {
                            if selected.adts && !valid_adts(&packet.storage[..packet.len]) {
                                return Err(SessionError::UnsupportedAudio(
                                    "AAC without ASC must contain validated ADTS frames".into(),
                                ));
                            }
                            if kind == TrackKind::Video {
                                packet.len = crate::codec::CodecInitialization::annex_b(
                                    &mut packet.storage,
                                    packet.len,
                                    selected.nal_length_bytes,
                                )
                                .map_err(err)?;
                                if selected.strip_dolby {
                                    let data = &mut packet.storage[..packet.len];
                                    let only_dolby = all_dolby_annex_b(data);
                                    let packed = crate::hot_paths::tvbox_rust_filter_hevc(
                                        data.as_mut_ptr(),
                                        data.len(),
                                    );
                                    packet.len = if only_dolby {
                                        0
                                    } else {
                                        packed as u32 as usize
                                    };
                                }
                            }
                            packet.prepared = true;
                        }
                        if packet.len == 0 {
                            if let Some(packet) = pending.take() {
                                queue.recycle(packet.storage);
                            }
                        } else {
                            let Some(decoder_ref) = decoder.as_mut() else {
                                return Err(SessionError::InvalidState);
                            };
                            if decoder_ref
                                .queue_input(
                                    &packet.storage[..packet.len],
                                    packet.pts_us as u64,
                                    packet.flags,
                                    0,
                                )
                                .map_err(err)?
                            {
                                if packet.discard {
                                    if discard_pts.len() == 128 {
                                        return Err(codec_error(
                                            kind,
                                            crate::codec::CodecError::InvalidOutput,
                                        ));
                                    }
                                    discard_pts.push_back(packet.pts_us);
                                }
                                if let Some(packet) = pending.take() {
                                    queue.recycle(packet.storage);
                                }
                            }
                        }
                    } else if queue.at_eos(generation) {
                        let Some(decoder_ref) = decoder.as_mut() else {
                            return Err(SessionError::InvalidState);
                        };
                        if decoder_ref
                            .queue_input(&[], c.target_us as u64, EOS, 0)
                            .map_err(err)?
                        {
                            input_eos = true;
                            eos_progress_us = c.clock.position(Instant::now());
                        }
                    }
                }
                let mut recreate = false;
                let Some(decoder_ref) = decoder.as_mut() else {
                    return Err(SessionError::InvalidState);
                };
                match decoder_ref.dequeue_output(2_000).map_err(err)? {
                    OutputEvent::TryAgain => {
                        thread::sleep(POLL);
                    }
                    OutputEvent::FormatChanged(format) => {
                        if kind == TrackKind::Video {
                            output_hdr = Some(HdrColor::read(&format, native_dv)?);
                        } else {
                            let spec = pcm_format(&format)?;
                            if pcm.is_some_and(|previous| previous != spec) {
                                // Format-change events carry no output lease. Drain
                                // the old sink on this owner, abort on a newer seek,
                                // then reopen with the real new PCM specification.
                                if !drain_audio(shared, generation, &mut audio)? {
                                    continue;
                                }
                                audio.take();
                            }
                            if audio.is_none() {
                                pcm = Some(spec);
                                audio = Some(
                                    NativeAudio::open(AudioSpec {
                                        sample_rate: spec.rate,
                                        channels: 2,
                                        format: PcmFormat::I16,
                                    })
                                    .map_err(SessionError::Audio)?,
                                );
                            }
                        }
                    }
                    OutputEvent::Buffer(output) => {
                        let info = output.info;
                        if info.size < 0 {
                            return Err(SessionError::InvalidTimestamp);
                        }
                        let discard_output = if let Some(index) = discard_pts
                            .iter()
                            .position(|pts| *pts == info.presentation_time_us)
                        {
                            discard_pts.remove(index);
                            true
                        } else {
                            false
                        };
                        if !shared.current(generation) {
                            output.release(false).map_err(err)?;
                            continue;
                        }
                        if kind == TrackKind::Video {
                            if output_hdr.is_none() {
                                output_hdr = Some(HdrColor::read(
                                    &output.output_format().map_err(err)?,
                                    native_dv,
                                )?);
                            }
                            let renderable = !discard_output
                                && info.flags & CODEC_CONFIG == 0
                                && (info.size > 0 || info.flags & EOS == 0)
                                && info.presentation_time_us >= c.target_us;
                            let mut lease = Some(output);
                            while renderable {
                                if !await_presentation(
                                    shared,
                                    generation,
                                    info.presentation_time_us,
                                    &mut None,
                                )? {
                                    break;
                                }
                                let live = lock(&shared.control);
                                if live.generation != generation || shared.should_stop() {
                                    break;
                                }
                                // A pause racing the clock wait retains the frame;
                                // only a seek/release discards this owner's lease.
                                if !live.clock.running {
                                    drop(live);
                                    continue;
                                }
                                let Some(out) = output_hdr.as_ref() else {
                                    return Err(SessionError::InvalidState);
                                };
                                let decision = HdrEvidence {
                                    playback_generation: generation,
                                    track: selected.info.index as u32,
                                    input: input_hdr.color(),
                                    output: Some(out.color()),
                                    native_dv: if native_dv {
                                        out.dv.or(input_hdr.dv)
                                    } else {
                                        None
                                    },
                                    sei: None,
                                }
                                .decide();
                                let space = crate::output::tvbox_hdr_dataspace(
                                    decision.packed(),
                                    live.display_types,
                                );
                                let Some(window) = window.as_ref() else {
                                    return Err(SessionError::VideoWindowRevoked);
                                };
                                window.with_native(|pointer| {
                                    if shared.should_stop() {
                                        return Err(SessionError::VideoWindowRevoked);
                                    }
                                    if last_hdr != Some((decision.packed(), space)) {
                                        let applied_space = set_dataspace_native(pointer, space)?;
                                        shared.event(SessionEvent::Hdr {
                                            generation,
                                            // Do not advertise HDR when the
                                            // producer rejected the requested
                                            // HDR dataspace and fell back to
                                            // BT.709.
                                            decision: (applied_space != crate::output::BT709
                                                || space == crate::output::BT709)
                                                .then_some(decision),
                                            dataspace: applied_space,
                                        });
                                        last_hdr = Some((decision.packed(), space));
                                    }
                                    let Some(output) = lease.take() else {
                                        return Err(SessionError::InvalidState);
                                    };
                                    output.release(true).map_err(err)?;
                                    shared.event(SessionEvent::VideoRendered {
                                        generation,
                                        pts_us: info.presentation_time_us,
                                    });
                                    Ok(())
                                })?;
                                break;
                            }
                            if let Some(output) = lease {
                                output.release(false).map_err(err)?;
                            }
                        } else {
                            if pcm.is_none() {
                                let spec = pcm_format(&output.output_format().map_err(err)?)?;
                                pcm = Some(spec);
                                audio = Some(
                                    NativeAudio::open(AudioSpec {
                                        sample_rate: spec.rate,
                                        channels: 2,
                                        format: PcmFormat::I16,
                                    })
                                    .map_err(SessionError::Audio)?,
                                );
                            }
                            if !discard_output && info.size > 0 && info.flags & CODEC_CONFIG == 0 {
                                let Some(spec) = pcm else {
                                    return Err(SessionError::InvalidPcm);
                                };
                                let bytes = output.bytes().map_err(err)?;
                                let frame_bytes = spec.channels as usize * spec.sample_bytes;
                                if bytes.len() % frame_bytes != 0 {
                                    return Err(SessionError::InvalidPcm);
                                }
                                let frames = bytes.len() / frame_bytes;
                                let skip = if info.presentation_time_us < c.target_us {
                                    (((i128::from(c.target_us)
                                        - i128::from(info.presentation_time_us))
                                        as u128
                                        * spec.rate as u128)
                                        .div_ceil(1_000_000))
                                    .min(frames as u128)
                                        as usize
                                } else {
                                    0
                                };
                                let mut cursor = skip;
                                while cursor < frames && shared.current(generation) {
                                    let count = (frames - cursor).min(PCM_CHUNK_FRAMES);
                                    let pts = info.presentation_time_us.saturating_add(
                                        (cursor as u128 * 1_000_000 / spec.rate as u128)
                                            .min(i64::MAX as u128)
                                            as i64,
                                    );
                                    if !await_presentation(shared, generation, pts, &mut audio)? {
                                        break;
                                    }
                                    let source = &bytes
                                        [cursor * frame_bytes..(cursor + count) * frame_bytes];
                                    if !spec.layout.downmix(
                                        source,
                                        &mut stereo,
                                        &mut normalized,
                                        spec.channels,
                                        spec.encoding,
                                        count,
                                        shared.downmix,
                                    ) {
                                        return Err(SessionError::InvalidPcm);
                                    }
                                    let speed = c.clock.speed_milli.clamp(250, 4000);
                                    let scaled_count = ((count as u64 * 1000)
                                        .saturating_add(speed as u64 - 1)
                                        / speed as u64)
                                        .clamp(1, (PCM_CHUNK_FRAMES * 4) as u64)
                                        as usize;
                                    for output in 0..scaled_count {
                                        let source = ((output as u64 * speed as u64) / 1000)
                                            .min(count.saturating_sub(1) as u64)
                                            as usize;
                                        scaled_stereo[output * 2] = stereo[source * 2];
                                        scaled_stereo[output * 2 + 1] = stereo[source * 2 + 1];
                                    }
                                    let mut written = 0;
                                    let mut progress_us =
                                        shared.snapshot().clock.position(Instant::now());
                                    while written < scaled_count && shared.current(generation) {
                                        if !await_presentation(shared, generation, pts, &mut audio)?
                                        {
                                            break;
                                        }
                                        let live = lock(&shared.control);
                                        if live.generation != generation || shared.should_stop() {
                                            break;
                                        }
                                        if !live.clock.running {
                                            continue;
                                        }
                                        let Some(audio) = audio.as_mut() else {
                                            return Err(SessionError::InvalidState);
                                        };
                                        let n = audio
                                            .write_i16(
                                                &scaled_stereo[written * 2..scaled_count * 2],
                                                0,
                                            )
                                            .map_err(SessionError::Audio)?;
                                        let position_us = live.clock.position(Instant::now());
                                        drop(live);
                                        written += n;
                                        if n == 0 {
                                            if position_us.saturating_sub(progress_us)
                                                > EOS_TIMEOUT_US
                                            {
                                                return Err(SessionError::AudioWriteTimeout);
                                            }
                                            thread::sleep(POLL);
                                        } else {
                                            progress_us = position_us;
                                        }
                                    }
                                    cursor += count;
                                }
                            }
                            output.release(false).map_err(err)?;
                        }
                        eos_progress_us = shared.snapshot().clock.position(Instant::now());
                        if info.flags & EOS != 0 && shared.current(generation) {
                            // A codec EOS flag is not AAudio hardware-drained EOS.
                            if kind == TrackKind::Audio
                                && !drain_audio(shared, generation, &mut audio)?
                            {
                                continue;
                            }
                            if shared.current(generation) {
                                if reconfiguration.is_some() {
                                    recreate = true;
                                } else {
                                    output_eos = true;
                                    eos_ack.store(generation, Ordering::Release);
                                }
                            }
                        }
                    }
                }
                if recreate {
                    // The output match/lease has ended. Delete old codec before
                    // configuring new CSD; no native output index crosses this barrier.
                    audio.take();
                    pcm = None;
                    output_hdr = None;
                    last_hdr = None;
                    discard_pts.clear();
                    drop(decoder.take());
                    let Some(next) = reconfiguration.take() else {
                        return Err(SessionError::InvalidState);
                    };
                    selected = next;
                    decoder = Some(create_native(&mut selected, window.as_ref(), shared)?);
                    native_dv = selected.info.mime == "video/dolby-vision";
                    input_hdr = if kind == TrackKind::Video {
                        HdrColor::read(&selected.format, native_dv)?
                    } else {
                        HdrColor::default()
                    };
                    if let Some(window) = &window {
                        let live = lock(&shared.control);
                        if live.generation == generation && !shared.should_stop() {
                            set_dataspace(window, crate::output::BT709)?;
                            shared.event(SessionEvent::Hdr {
                                generation,
                                decision: None,
                                dataspace: crate::output::BT709,
                            });
                        }
                    }
                    input_eos = false;
                    output_eos = false;
                    eos_progress_us = shared.snapshot().clock.position(Instant::now());
                    shared.event(SessionEvent::DecoderSelected {
                        generation,
                        kind,
                        mime: selected.info.mime.clone(),
                        dolby_base_fallback: selected.strip_dolby,
                    });
                }
            }
            Ok(())
        })();
        if let Some(p) = pending {
            queue.recycle(p.storage);
        }
        // Codec deletion must precede dropping the independently acquired window.
        drop(audio);
        drop(decoder);
        if let Some(window) = &window {
            let live = lock(&shared.control);
            match set_dataspace(window, crate::output::BT709) {
                Ok(applied_space) => shared.event(SessionEvent::Hdr {
                    generation: live.generation,
                    decision: None,
                    dataspace: applied_space,
                }),
                Err(SessionError::VideoWindowRevoked) => {}
                Err(error) => {
                    shared.event(SessionEvent::Error(error.clone()));
                    if result.is_ok() {
                        return Err(error);
                    }
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aac_adts_is_validated_before_native_codec_submission() {
        let packet = [0xff, 0xf1, 0x50, 0x80, 1, 0x1f, 0xfc, 0];
        assert!(valid_adts(&packet));
        assert!(!valid_adts(&packet[..7]));
        let mut bad = packet;
        bad[6] |= 1;
        assert!(!valid_adts(&bad));
        assert!(!valid_adts(&[0; 8]));
    }
    #[test]
    fn only_dolby_metadata_packets_are_not_submitted_as_hevc_pictures() {
        assert!(all_dolby_annex_b(&[
            0, 0, 0, 1, 0x7c, 1, 9, 0, 0, 1, 0x7e, 1, 8
        ]));
        assert!(!all_dolby_annex_b(&[
            0, 0, 0, 1, 0x7c, 1, 9, 0, 0, 1, 0x26, 1, 8
        ]));
        assert!(!all_dolby_annex_b(&[0, 0, 1, 0x7c]));
        assert!(!all_dolby_annex_b(&[]));
    }
    #[test]
    fn clock_pause_resume_seek_are_monotonic_and_do_not_count_pause_time() {
        let now = Instant::now();
        let mut clock = MediaClock::new(now);
        clock.set_running(true, now);
        assert_eq!(clock.position(now + Duration::from_micros(100)), 100);
        clock.set_running(false, now + Duration::from_micros(100));
        assert_eq!(clock.position(now + Duration::from_secs(100)), 100);
        clock.set_running(true, now + Duration::from_secs(100));
        assert_eq!(clock.position(now + Duration::from_secs(101)), 1_000_100);
        clock.seek(50, now + Duration::from_secs(101));
        assert_eq!(clock.position(now + Duration::from_secs(102)), 1_000_050);
        clock.set_running(false, now + Duration::from_secs(102));
        clock.seek(500, now + Duration::from_secs(102));
        assert_eq!(clock.position(now + Duration::from_secs(103)), 500);
    }
    #[test]
    fn changing_speed_reanchors_without_jumping_and_rejects_extremes() {
        let now = Instant::now();
        let mut control = Control::new(&SessionConfig::default(), now);
        control.apply(SessionCommand::Play, now).unwrap();
        control.owners_ready(now);
        control
            .apply(SessionCommand::SetSpeed(2000), now + Duration::from_secs(2))
            .unwrap();
        assert_eq!(
            control.clock.position(now + Duration::from_secs(3)),
            4_000_000
        );
        assert_eq!(
            control.apply(SessionCommand::SetSpeed(100), now),
            Err(SessionError::InvalidConfig)
        );
    }
    #[test]
    fn byte_budget_bounds_held_and_queued_storage_not_only_packet_count() {
        let budget = PacketBudget {
            bytes: 1000,
            max_packet_bytes: 256,
        };
        assert_eq!(budget.slots(), Ok(3));
        assert!(budget.slots().unwrap() * budget.max_packet_bytes <= budget.bytes);
        for budget in [
            PacketBudget {
                bytes: 1000,
                max_packet_bytes: 0,
            },
            PacketBudget {
                bytes: 256,
                max_packet_bytes: 256,
            },
            PacketBudget {
                bytes: usize::MAX,
                max_packet_bytes: 256,
            },
        ] {
            assert_eq!(budget.slots(), Err(SessionError::InvalidConfig));
        }
    }
    #[test]
    fn seek_fences_generations_and_clock_waits_for_all_owner_acknowledgements() {
        let now = Instant::now();
        let mut c = Control::new(&SessionConfig::default(), now);
        c.apply(SessionCommand::Play, now).unwrap();
        assert_eq!(c.clock.position(now + Duration::from_secs(10)), 0);
        c.owners_ready(now + Duration::from_secs(10));
        assert_eq!(c.state, SessionState::Playing);
        c.apply(
            SessionCommand::Seek {
                position_us: 2_000_000,
            },
            now + Duration::from_secs(11),
        )
        .unwrap();
        assert_eq!(c.generation, 2);
        assert_eq!(c.state, SessionState::Seeking);
        assert_eq!(c.clock.position(now + Duration::from_secs(100)), 2_000_000);
        c.apply(SessionCommand::Pause, now + Duration::from_secs(12))
            .unwrap();
        c.apply(
            SessionCommand::Seek { position_us: 500 },
            now + Duration::from_secs(13),
        )
        .unwrap();
        assert_eq!(c.generation, 3);
        c.owners_ready(now + Duration::from_secs(14));
        assert_eq!(c.state, SessionState::Paused);
        assert_eq!(c.clock.position(now + Duration::from_secs(15)), 500);
        c.apply(SessionCommand::Resume, now + Duration::from_secs(15))
            .unwrap();
        assert_eq!(c.clock.position(now + Duration::from_secs(16)), 1_000_500);
        c.apply(SessionCommand::Release, now + Duration::from_secs(16))
            .unwrap();
        assert_eq!(c.generation, 4);
        assert_eq!(c.state, SessionState::Released);
        assert_eq!(c.clock.position(now + Duration::from_secs(200)), 1_000_500);
        assert_eq!(
            c.apply(SessionCommand::Resume, now),
            Err(SessionError::InvalidState)
        );
        c.apply(SessionCommand::Release, now).unwrap();
        assert_eq!(c.generation, 4);
    }
    #[test]
    fn invalid_seek_and_generation_overflow_leave_control_unchanged() {
        let now = Instant::now();
        let mut c = Control::new(&SessionConfig::default(), now);
        assert_eq!(
            c.apply(SessionCommand::Seek { position_us: -1 }, now),
            Err(SessionError::InvalidTimestamp)
        );
        assert_eq!(c.generation, 1);
        assert_eq!(c.state, SessionState::Preparing);
        c.generation = u64::MAX;
        assert_eq!(
            c.apply(SessionCommand::Seek { position_us: 5 }, now),
            Err(SessionError::InvalidState)
        );
        assert_eq!(c.target_us, 0);
        assert_eq!(c.state, SessionState::Preparing);
    }
    #[test]
    fn masked_quad_five_and_seven_channel_pcm_uses_real_downmix_and_rear_center() {
        for (channels, values, expected) in [
            (4, vec![100_i16, -200, 1000, 2000], [600_i16, 800]),
            (5, vec![100, -200, 1000, 2000, -3000], [1807, -993]),
            (
                7,
                vec![100, -200, 1000, 2000, -3000, 4000, 5000],
                [2307, 5507],
            ),
        ] {
            let layout = PcmLayout::new(channels, None).unwrap();
            for encoding in [2, 4] {
                let input: Vec<u8> = if encoding == 2 {
                    values.iter().flat_map(|v| v.to_le_bytes()).collect()
                } else {
                    values
                        .iter()
                        .flat_map(|v| (*v as f32 / 32767.0).to_le_bytes())
                        .collect()
                };
                let mut stereo = [0_i16; 2];
                let mut scratch = [0_u8; 32];
                assert!(layout.downmix(
                    &input,
                    &mut stereo,
                    &mut scratch,
                    channels,
                    encoding,
                    1,
                    true,
                ));
                assert_eq!(stereo, expected, "channels={channels}, encoding={encoding}");
            }
        }
        let layout = PcmLayout::new(7, Some(0x18dc)).unwrap(); // 7.0, no LFE.
        let input: Vec<u8> = [100_i16, -200, 1000, 2000, -3000, 4000, 5000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let mut stereo = [0_i16; 2];
        assert!(layout.downmix(&input, &mut stereo, &mut [0; 32], 7, 2, 1, true));
        assert_eq!(stereo, [3807, 1507]);
    }
    #[test]
    fn pcm_position_masks_and_scratch_bounds_are_checked() {
        assert!(PcmLayout::new(2, Some(0x1c)).is_err());
        assert!(PcmLayout::new(3, Some(0x10c)).is_err()); // unsupported front wide.
        let layout = PcmLayout::new(4, Some(0xcc)).unwrap();
        let mut stereo = [123_i16; 2];
        assert!(!layout.downmix(&[0; 8], &mut stereo, &mut [0; 15], 4, 2, 1, true));
        assert_eq!(stereo, [123; 2]);
        assert!(!layout.downmix(&[0; 7], &mut stereo, &mut [0; 32], 4, 2, 1, true));
    }
    #[test]
    fn passthrough_and_disabled_tracks_are_not_fake_success() {
        let mut config = SessionConfig::default();
        assert_eq!(config.validate(), Ok(()));
        config.audio_mode = AudioMode::Passthrough;
        assert_eq!(config.validate(), Err(SessionError::UnsupportedPassthrough));
        config.audio_mode = AudioMode::PcmStereo;
        config.video = TrackSelection::Disabled;
        config.audio = TrackSelection::Disabled;
        assert_eq!(config.validate(), Err(SessionError::NoTracks));
    }
    #[test]
    fn disabled_downmix_keeps_front_stereo_without_matrix_gain() {
        let layout = PcmLayout::new(6, None).unwrap();
        let input: Vec<u8> = [100_i16, -200, 30_000, 30_000, 8_000, -8_000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let mut stereo = [0_i16; 2];
        assert!(layout.downmix(&input, &mut stereo, &mut [0; 32], 6, 2, 1, false));
        assert_eq!(stereo, [100, -200]);
    }
}
