//! Single-owner FFmpeg 8 demuxer. The SDK is linked into the Rust/native product,
//! not loaded through a Java player or an application C++ bridge.
//!
//! Build with TVBOX_FFMPEG_BINDINGS pointing to the matching SDK bindings.rs and
//! link --wrap=avio_find_protocol_name. HTTP, HTTPS, redirects and HLS AES-128
//! are owned here; FFmpeg owns actual HLS/DASH/container/RTP demuxing.
//! This does not provide LL-HLS, DRM, multi-Period DASH, RTSPS, or ABR policy.
//! All operations, including destruction, must run on the demux owner thread.
#![cfg(target_os = "android")]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fmt;
use std::io::{self, Read};
use std::marker::PhantomData;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::Once;
use tvbox_network::{
    ByteRange, CancellationToken, Headers, Request, ReqwestTransport, Transport, ValidatedUrl,
};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]
mod ffi {
    include!(env!("TVBOX_FFMPEG_BINDINGS"));
}

const IO_BYTES: usize = 32 * 1024;
const HTTP_WINDOW: i64 = 256 * 1024;
const MAX_MANIFEST: i64 = 2 * 1024 * 1024;
const MAX_PACKET: usize = 8 * 1024 * 1024;
const MAX_EXTRADATA: usize = 1024 * 1024;
const MAX_SIDE_DATA: usize = 64 * 1024;
const MAX_TRACKS: usize = 32;
const MAX_ACTIVE_IO: usize = 16;
const MAX_REQUESTS: u32 = 65_536;
const MAX_AES_SEEK: i64 = 32 * 1024 * 1024;
const AVERROR_EOF: i32 = -541_478_725;
const AVERROR_EXIT: i32 = -1_414_092_869;
const EIO: i32 = -5;
const EINVAL: i32 = -22;
const ENOSYS: i32 = -38;
static INITIALIZE: Once = Once::new();

extern "C" {
    fn __real_avio_find_protocol_name(url: *const c_char) -> *const c_char;
}

/// Stock HLS/DASH check the protocol name before invoking io_open. No native
/// HTTPS protocol/TLS library is needed, but the link-time wrapper is mandatory.
#[no_mangle]
pub unsafe extern "C" fn __wrap_avio_find_protocol_name(url: *const c_char) -> *const c_char {
    if url.is_null() {
        return ptr::null();
    }
    if unsafe { CStr::from_ptr(url) }
        .to_bytes()
        .starts_with(b"https:")
    {
        return b"https\0".as_ptr().cast();
    }
    unsafe { __real_avio_find_protocol_name(url) }
}

#[derive(Debug)]
pub enum DemuxError {
    Cancelled,
    Invalid(&'static str),
    Unsupported(&'static str),
    Network,
    Media(i32),
    PacketTooLarge { required: usize, capacity: usize },
}
impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("demux cancelled"),
            Self::Invalid(reason) => write!(f, "invalid demux input: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported demux feature: {reason}"),
            Self::Network => f.write_str("demux HTTP operation failed"),
            Self::Media(code) => write!(f, "FFmpeg demux error {code}"),
            Self::PacketTooLarge { required, capacity } => {
                write!(f, "packet needs {required} bytes, capacity {capacity}")
            }
        }
    }
}
impl std::error::Error for DemuxError {}
type Result<T> = std::result::Result<T, DemuxError>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Rational {
    pub num: i32,
    pub den: i32,
}
impl From<ffi::AVRational> for Rational {
    fn from(value: ffi::AVRational) -> Self {
        Self {
            num: value.num,
            den: value.den,
        }
    }
}
#[derive(Clone, Debug)]
pub struct MasteringDisplay {
    pub primaries: [[Rational; 2]; 3],
    pub white_point: [Rational; 2],
    pub min_luminance: Rational,
    pub max_luminance: Rational,
    pub has_primaries: bool,
    pub has_luminance: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct ContentLight {
    pub max_cll: u32,
    pub max_fall: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct DolbyVision {
    pub version_major: u8,
    pub version_minor: u8,
    pub profile: u8,
    pub level: u8,
    pub rpu_present: bool,
    pub enhancement_layer: bool,
    pub base_layer: bool,
    pub base_layer_compatibility_id: u8,
}
#[derive(Clone, Debug, Default)]
pub struct StaticMetadata {
    pub mastering_display: Option<MasteringDisplay>,
    pub content_light: Option<ContentLight>,
    pub dolby_vision: Option<DolbyVision>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
    Other,
}
#[derive(Clone, Debug)]
pub struct Track {
    pub index: usize,
    pub kind: TrackKind,
    pub codec_id: i32,
    pub mime: Option<&'static str>,
    pub extradata: Vec<u8>,
    pub time_base: Rational,
    pub width: i32,
    pub height: i32,
    pub sample_rate: i32,
    pub channels: i32,
    pub bit_rate: i64,
    pub color_range: i32,
    pub color_primaries: i32,
    pub color_transfer: i32,
    pub color_space: i32,
    pub metadata: StaticMetadata,
}
#[derive(Clone, Debug)]
pub struct PacketInfo {
    pub track: usize,
    pub size: usize,
    pub flags: i32,
    pub pts_us: Option<i64>,
    pub dts_us: Option<i64>,
    pub duration_us: i64,
    pub byte_position: Option<i64>,
    pub metadata: StaticMetadata,
    /// May change codec configuration after a discontinuity. Already bounded.
    pub new_extradata: Option<Vec<u8>>,
}

struct Dict(*mut ffi::AVDictionary);
impl Dict {
    fn new() -> Self {
        Self(ptr::null_mut())
    }
    fn set(&mut self, name: &'static [u8], value: &str) -> Result<()> {
        let value = CString::new(value).map_err(|_| DemuxError::Invalid("NUL in option"))?;
        status(unsafe { ffi::av_dict_set(&mut self.0, name.as_ptr().cast(), value.as_ptr(), 0) })
    }
}
impl Drop for Dict {
    fn drop(&mut self) {
        unsafe { ffi::av_dict_free(&mut self.0) };
    }
}

/// Intentionally !Send and !Sync: create this on the existing demux worker, not
/// the UI thread. CancellationToken is the only cross-thread control surface.
pub struct Demux {
    format: *mut ffi::AVFormatContext,
    packet: *mut ffi::AVPacket,
    broker: Box<Broker>,
    tracks: Vec<Track>,
    pending: bool,
    _owner_thread: PhantomData<Rc<()>>,
}
impl Demux {
    pub fn open(uri: &str, headers: &Headers, cancellation: CancellationToken) -> Result<Self> {
        let transport = ReqwestTransport::new().map_err(|_| DemuxError::Network)?;
        Self::open_with_transport(uri, headers, cancellation, transport)
    }
    /// A caller can share the existing network connection pool across sessions.
    pub fn open_with_transport(
        uri: &str,
        headers: &Headers,
        cancellation: CancellationToken,
        transport: ReqwestTransport,
    ) -> Result<Self> {
        if uri.len() > 8192 || uri.as_bytes().contains(&0) {
            return Err(DemuxError::Invalid("URL length or NUL"));
        }
        let scheme = uri
            .split_once(':')
            .map(|(value, _)| value.to_ascii_lowercase())
            .unwrap_or_default();
        let rtsp = scheme == "rtsp";
        let direct_protocol = matches!(
            scheme.as_str(),
            "rtsp" | "rtsps" | "rtmp" | "rtmps" | "srt" | "udp" | "tcp" | "rtp" | "ftp" | "data"
        );
        if scheme == "rtsps" {
            return Err(DemuxError::Unsupported(
                "RTSPS needs a TLS-capable RTSP transport",
            ));
        }
        let root_origin = if direct_protocol {
            String::new()
        } else {
            url_origin(uri)?
        };
        validate_headers(headers)?;
        if unsafe { ffi::avformat_version() >> 16 != 62 || ffi::avcodec_version() >> 16 != 62 } {
            return Err(DemuxError::Unsupported("requires the pinned FFmpeg 8 ABI"));
        }
        INITIALIZE.call_once(|| unsafe {
            // Stock demux logs include signed URLs and encryption key URLs.
            ffi::av_log_set_level(-8);
            // Process-wide per-allocation cap, NOT a total-memory guarantee.
            ffi::av_max_alloc(64 * 1024 * 1024);
            ffi::avformat_network_init();
        });
        let mut result = Self {
            format: unsafe { ffi::avformat_alloc_context() },
            packet: unsafe { ffi::av_packet_alloc() },
            broker: Box::new(Broker {
                transport,
                headers: headers.clone(),
                root_origin,
                cancellation,
                io: RefCell::new(HashMap::new()),
                requests: Cell::new(0),
                last_error: RefCell::new(None),
            }),
            tracks: Vec::new(),
            pending: false,
            _owner_thread: PhantomData,
        };
        if result.format.is_null() || result.packet.is_null() {
            return Err(DemuxError::Invalid("FFmpeg allocation failed"));
        }
        result.broker.check()?;
        unsafe {
            let context = &mut *result.format;
            context.opaque = (&mut *result.broker as *mut Broker).cast();
            context.io_open = (!direct_protocol).then_some(open_io);
            context.io_close2 = Some(close_io);
            context.interrupt_callback.callback = Some(interrupted);
            context.interrupt_callback.opaque = context.opaque;
            if !direct_protocol {
                context.flags |= ffi::AVFMT_FLAG_CUSTOM_IO as i32;
            }
            context.probesize = 1024 * 1024;
            context.max_analyze_duration = 2_000_000;
            context.max_streams = MAX_TRACKS as i32;
            context.max_index_size = 1024 * 1024;
        }
        let url = CString::new(uri).map_err(|_| DemuxError::Invalid("NUL in URL"))?;
        let mut options = Dict::new();
        if rtsp {
            options.set(b"rtsp_transport\0", "tcp")?;
            options.set(b"timeout\0", "10000000")?;
            // Native RTSP control/RTP sockets do not pass through custom io_open.
        } else if !direct_protocol {
            options.set(b"http_persistent\0", "0")?;
            options.set(b"http_multiple\0", "0")?;
        }
        let code = unsafe {
            ffi::avformat_open_input(
                &mut result.format,
                url.as_ptr(),
                ptr::null(),
                &mut options.0,
            )
        };
        result.operation_status(code)?;
        let code = unsafe { ffi::avformat_find_stream_info(result.format, ptr::null_mut()) };
        result.operation_status(code)?;
        result.tracks = unsafe { collect_tracks(result.format) }?;
        Ok(result)
    }
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }
    pub fn start_time_us(&self) -> Option<i64> {
        let value = unsafe { (*self.format).start_time };
        (value != i64::MIN).then_some(value)
    }
    pub fn duration_us(&self) -> Option<i64> {
        let value = unsafe { (*self.format).duration };
        (value >= 0).then_some(value)
    }
    pub fn cancellation(&self) -> CancellationToken {
        self.broker.cancellation.clone()
    }
    pub fn select_tracks(&mut self, selected: &[usize]) -> Result<()> {
        if selected.iter().any(|index| *index >= self.tracks.len()) {
            return Err(DemuxError::Invalid("track index"));
        }
        unsafe {
            for index in 0..self.tracks.len() {
                let stream = *(*self.format).streams.add(index);
                (*stream).discard = if selected.contains(&index) {
                    ffi::AVDISCARD_DEFAULT
                } else {
                    ffi::AVDISCARD_ALL
                };
            }
        }
        Ok(())
    }
    /// Retains the current packet on a too-small caller buffer, so the caller
    /// can retry without dropping a compressed sample. Never allocates a movie Vec.
    pub fn read_packet_into(&mut self, output: &mut [u8]) -> Result<Option<PacketInfo>> {
        self.broker.check()?;
        if !self.pending {
            unsafe { ffi::av_packet_unref(self.packet) };
            let code = unsafe { ffi::av_read_frame(self.format, self.packet) };
            if code == AVERROR_EOF {
                self.broker.check()?;
                if let Some(error) = self.broker.last_error.borrow_mut().take() {
                    return Err(error);
                }
                return Ok(None);
            }
            self.operation_status(code)?;
            self.pending = true;
        }
        let packet = unsafe { &*self.packet };
        let track = usize::try_from(packet.stream_index)
            .map_err(|_| DemuxError::Invalid("packet track"))?;
        let size =
            usize::try_from(packet.size).map_err(|_| DemuxError::Invalid("packet length"))?;
        if track >= self.tracks.len() || (size != 0 && packet.data.is_null()) {
            return Err(DemuxError::Invalid("packet track/data"));
        }
        if size > MAX_PACKET {
            self.skip_packet();
            return Err(DemuxError::PacketTooLarge {
                required: size,
                capacity: MAX_PACKET,
            });
        }
        if size > output.len() {
            return Err(DemuxError::PacketTooLarge {
                required: size,
                capacity: output.len(),
            });
        }
        let side = unsafe { checked_side_data(packet.side_data, packet.side_data_elems) }?;
        let info = PacketInfo {
            track,
            size,
            flags: packet.flags,
            pts_us: timestamp(packet.pts, self.tracks[track].time_base),
            dts_us: timestamp(packet.dts, self.tracks[track].time_base),
            duration_us: timestamp(packet.duration, self.tracks[track].time_base).unwrap_or(0),
            byte_position: (packet.pos >= 0).then_some(packet.pos),
            metadata: unsafe { static_metadata(side) }?,
            new_extradata: side
                .iter()
                .find(|item| item.type_ == ffi::AV_PKT_DATA_NEW_EXTRADATA)
                .map(|item| unsafe { copied_bytes(item.data, item.size, MAX_EXTRADATA) })
                .transpose()?,
        };
        self.broker.check()?;
        if size > 0 {
            output[..size]
                .copy_from_slice(unsafe { std::slice::from_raw_parts(packet.data, size) });
        }
        self.skip_packet();
        Ok(Some(info))
    }
    pub fn skip_packet(&mut self) {
        unsafe { ffi::av_packet_unref(self.packet) };
        self.pending = false;
    }
    /// Media-relative seek. Packet PTS/DTS remain FFmpeg timestamps; callers
    /// can use start_time_us() when anchoring the existing presentation clock.
    pub fn seek(&mut self, position_us: i64) -> Result<()> {
        if position_us < 0 {
            return Err(DemuxError::Invalid("negative seek"));
        }
        self.broker.check()?;
        self.skip_packet();
        let timestamp = position_us
            .checked_add(self.start_time_us().unwrap_or(0))
            .ok_or(DemuxError::Invalid("seek timestamp overflow"))?;
        let code =
            unsafe { ffi::avformat_seek_file(self.format, -1, i64::MIN, timestamp, i64::MAX, 0) };
        self.operation_status(code)?;
        unsafe { ffi::avformat_flush(self.format) };
        Ok(())
    }
    fn operation_status(&self, code: i32) -> Result<()> {
        self.broker.check()?;
        if code >= 0 {
            self.broker.last_error.borrow_mut().take();
            return Ok(());
        }
        if let Some(error) = self.broker.last_error.borrow_mut().take() {
            return Err(error);
        }
        status(code)
    }
}
impl Drop for Demux {
    fn drop(&mut self) {
        unsafe {
            ffi::av_packet_free(&mut self.packet);
            ffi::avformat_close_input(&mut self.format);
        }
        // CUSTOM_IO leaves root pb to us. Nested contexts have already closed;
        // reclaim remaining broker-owned IO before releasing callback userdata.
        self.broker.close_all();
    }
}
fn status(code: i32) -> Result<()> {
    if code < 0 {
        Err(DemuxError::Media(code))
    } else {
        Ok(())
    }
}
fn timestamp(value: i64, base: Rational) -> Option<i64> {
    if value == i64::MIN || base.den <= 0 || base.num <= 0 {
        None
    } else {
        Some(unsafe {
            ffi::av_rescale_q(
                value,
                ffi::AVRational {
                    num: base.num,
                    den: base.den,
                },
                ffi::AVRational {
                    num: 1,
                    den: 1_000_000,
                },
            )
        })
    }
}
unsafe fn copied_bytes(data: *const u8, size: usize, maximum: usize) -> Result<Vec<u8>> {
    if size > maximum || (size != 0 && data.is_null()) {
        return Err(DemuxError::Invalid("oversized/null metadata"));
    }
    if size == 0 {
        Ok(Vec::new())
    } else {
        Ok(unsafe { std::slice::from_raw_parts(data, size) }.to_vec())
    }
}
unsafe fn checked_side_data<'a>(
    data: *const ffi::AVPacketSideData,
    count: i32,
) -> Result<&'a [ffi::AVPacketSideData]> {
    let count = usize::try_from(count).map_err(|_| DemuxError::Invalid("side data count"))?;
    if count > 64 || (count != 0 && data.is_null()) {
        return Err(DemuxError::Invalid("side data count/pointer"));
    }
    if count == 0 {
        return Ok(&[]);
    }
    let side = unsafe { std::slice::from_raw_parts(data, count) };
    let mut total = 0usize;
    for item in side {
        total = total
            .checked_add(item.size)
            .ok_or(DemuxError::Invalid("side data overflow"))?;
        if total > MAX_SIDE_DATA || (item.size != 0 && item.data.is_null()) {
            return Err(DemuxError::Invalid("side data budget"));
        }
    }
    Ok(side)
}
unsafe fn static_metadata(side: &[ffi::AVPacketSideData]) -> Result<StaticMetadata> {
    let mut result = StaticMetadata::default();
    for item in side {
        if item.type_ == ffi::AV_PKT_DATA_MASTERING_DISPLAY_METADATA
            && item.size >= std::mem::size_of::<ffi::AVMasteringDisplayMetadata>()
        {
            let value =
                unsafe { ptr::read_unaligned(item.data.cast::<ffi::AVMasteringDisplayMetadata>()) };
            result.mastering_display = Some(MasteringDisplay {
                primaries: value.display_primaries.map(|row| row.map(Into::into)),
                white_point: value.white_point.map(Into::into),
                min_luminance: value.min_luminance.into(),
                max_luminance: value.max_luminance.into(),
                has_primaries: value.has_primaries != 0,
                has_luminance: value.has_luminance != 0,
            });
        } else if item.type_ == ffi::AV_PKT_DATA_CONTENT_LIGHT_LEVEL
            && item.size >= std::mem::size_of::<ffi::AVContentLightMetadata>()
        {
            let value =
                unsafe { ptr::read_unaligned(item.data.cast::<ffi::AVContentLightMetadata>()) };
            result.content_light = Some(ContentLight {
                max_cll: value.MaxCLL,
                max_fall: value.MaxFALL,
            });
        } else if item.type_ == ffi::AV_PKT_DATA_DOVI_CONF
            && item.size >= std::mem::size_of::<ffi::AVDOVIDecoderConfigurationRecord>()
        {
            let value = unsafe {
                ptr::read_unaligned(item.data.cast::<ffi::AVDOVIDecoderConfigurationRecord>())
            };
            result.dolby_vision = Some(DolbyVision {
                version_major: value.dv_version_major,
                version_minor: value.dv_version_minor,
                profile: value.dv_profile,
                level: value.dv_level,
                rpu_present: value.rpu_present_flag != 0,
                enhancement_layer: value.el_present_flag != 0,
                base_layer: value.bl_present_flag != 0,
                base_layer_compatibility_id: value.dv_bl_signal_compatibility_id,
            });
        }
    }
    Ok(result)
}
unsafe fn collect_tracks(format: *mut ffi::AVFormatContext) -> Result<Vec<Track>> {
    let context = unsafe { &*format };
    let count = context.nb_streams as usize;
    if count == 0 || count > MAX_TRACKS || context.streams.is_null() {
        return Err(DemuxError::Invalid("track count"));
    }
    let mut tracks = Vec::with_capacity(count);
    for index in 0..count {
        let stream = unsafe { *context.streams.add(index) };
        if stream.is_null() || unsafe { (*stream).codecpar.is_null() } {
            return Err(DemuxError::Invalid("track format"));
        }
        let stream = unsafe { &*stream };
        let parameters = unsafe { &*stream.codecpar };
        let extra_size = usize::try_from(parameters.extradata_size)
            .map_err(|_| DemuxError::Invalid("codec extradata length"))?;
        let side = unsafe {
            checked_side_data(parameters.coded_side_data, parameters.nb_coded_side_data)
        }?;
        let kind = match parameters.codec_type {
            ffi::AVMEDIA_TYPE_VIDEO => TrackKind::Video,
            ffi::AVMEDIA_TYPE_AUDIO => TrackKind::Audio,
            ffi::AVMEDIA_TYPE_SUBTITLE => TrackKind::Subtitle,
            _ => TrackKind::Other,
        };
        if stream.time_base.den <= 0 || stream.time_base.num <= 0 {
            return Err(DemuxError::Invalid("track time base"));
        }
        tracks.push(Track {
            index,
            kind,
            codec_id: parameters.codec_id as i32,
            mime: codec_mime(parameters.codec_id),
            extradata: unsafe { copied_bytes(parameters.extradata, extra_size, MAX_EXTRADATA) }?,
            time_base: stream.time_base.into(),
            width: parameters.width,
            height: parameters.height,
            sample_rate: parameters.sample_rate,
            channels: parameters.ch_layout.nb_channels,
            bit_rate: parameters.bit_rate,
            color_range: parameters.color_range as i32,
            color_primaries: parameters.color_primaries as i32,
            color_transfer: parameters.color_trc as i32,
            color_space: parameters.color_space as i32,
            metadata: unsafe { static_metadata(side) }?,
        });
    }
    Ok(tracks)
}
fn codec_mime(codec: ffi::AVCodecID) -> Option<&'static str> {
    match codec {
        ffi::AV_CODEC_ID_H264 => Some("video/avc"),
        ffi::AV_CODEC_ID_HEVC => Some("video/hevc"),
        ffi::AV_CODEC_ID_MPEG2VIDEO => Some("video/mpeg2"),
        ffi::AV_CODEC_ID_MPEG4 => Some("video/mp4v-es"),
        ffi::AV_CODEC_ID_VP8 => Some("video/x-vnd.on2.vp8"),
        ffi::AV_CODEC_ID_VP9 => Some("video/x-vnd.on2.vp9"),
        ffi::AV_CODEC_ID_AAC => Some("audio/mp4a-latm"),
        ffi::AV_CODEC_ID_MP3 => Some("audio/mpeg"),
        ffi::AV_CODEC_ID_AC3 => Some("audio/ac3"),
        ffi::AV_CODEC_ID_EAC3 => Some("audio/eac3"),
        ffi::AV_CODEC_ID_FLAC => Some("audio/flac"),
        ffi::AV_CODEC_ID_OPUS => Some("audio/opus"),
        ffi::AV_CODEC_ID_VORBIS => Some("audio/vorbis"),
        _ => None,
    }
}

struct Broker {
    transport: ReqwestTransport,
    headers: Headers,
    root_origin: String,
    cancellation: CancellationToken,
    io: RefCell<HashMap<usize, *mut IoState>>,
    requests: Cell<u32>,
    last_error: RefCell<Option<DemuxError>>,
}
impl Broker {
    fn check(&self) -> Result<()> {
        if self.cancellation.is_cancelled() {
            Err(DemuxError::Cancelled)
        } else {
            Ok(())
        }
    }
    fn request(&self) -> Result<()> {
        self.check()?;
        let next = self
            .requests
            .get()
            .checked_add(1)
            .ok_or(DemuxError::Invalid("request budget"))?;
        if next > MAX_REQUESTS {
            return Err(DemuxError::Unsupported("session request budget exhausted"));
        }
        self.requests.set(next);
        Ok(())
    }
    fn error(&self, error: DemuxError) -> i32 {
        let code = match &error {
            DemuxError::Cancelled => AVERROR_EXIT,
            DemuxError::Unsupported(_) => ENOSYS,
            DemuxError::Invalid(_) => EINVAL,
            DemuxError::Media(code) => *code,
            _ => EIO,
        };
        if let Ok(mut slot) = self.last_error.try_borrow_mut() {
            *slot = Some(error);
        }
        code
    }
    fn close_all(&self) {
        let handles: Vec<_> = self.io.borrow_mut().drain().collect();
        for (handle, state) in handles {
            unsafe { free_io(handle as *mut ffi::AVIOContext, state) };
        }
    }
}
unsafe extern "C" fn interrupted(opaque: *mut c_void) -> c_int {
    if opaque.is_null() {
        1
    } else {
        unsafe { &*opaque.cast::<Broker>() }
            .cancellation
            .is_cancelled() as i32
    }
}
unsafe extern "C" fn open_io(
    format: *mut ffi::AVFormatContext,
    out: *mut *mut ffi::AVIOContext,
    url: *const c_char,
    flags: c_int,
    options: *mut *mut ffi::AVDictionary,
) -> c_int {
    if format.is_null() || out.is_null() || url.is_null() {
        return EINVAL;
    }
    let opaque = unsafe { (*format).opaque };
    if opaque.is_null() {
        return EINVAL;
    }
    let broker = unsafe { &*opaque.cast::<Broker>() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        broker.check()?;
        if flags & ffi::AVIO_FLAG_WRITE as i32 != 0 {
            return Err(DemuxError::Unsupported("write IO"));
        }
        if broker.io.borrow().len() >= MAX_ACTIVE_IO {
            return Err(DemuxError::Unsupported("simultaneous nested IO budget"));
        }
        let url = unsafe { CStr::from_ptr(url) }
            .to_str()
            .map_err(|_| DemuxError::Invalid("non-UTF8 URL"))?;
        if url.len() > 8192 {
            return Err(DemuxError::Invalid("nested URL length"));
        }
        let base = unsafe { option_i64(options, b"offset\0") }?.unwrap_or(0);
        let end = unsafe { option_i64(options, b"end_offset\0") }?;
        if base < 0 || end.is_some_and(|end| end <= base) {
            return Err(DemuxError::Invalid("IO byte range"));
        }
        let (plain_url, crypto) = if let Some(value) = url
            .strip_prefix("crypto+")
            .or_else(|| url.strip_prefix("crypto:"))
        {
            (value, true)
        } else {
            (url, false)
        };
        // No file/pipe/data URLs from remote manifests: that would bypass the
        // app sandbox and turn a playlist into a local-file exfiltration path.
        ValidatedUrl::new(plain_url)
            .map_err(|_| DemuxError::Unsupported("nested IO scheme or credentials"))?;
        let source_origin = url_origin(plain_url)?;
        if broker.root_origin.starts_with("https://") && source_origin.starts_with("http://") {
            return Err(DemuxError::Unsupported(
                "HTTPS playlist references cleartext HTTP",
            ));
        }
        let raw = HttpReader::open(
            NonNull::from(broker),
            plain_url.to_owned(),
            base,
            end,
            0,
            None,
        )?;
        let source = if crypto {
            let mut key = unsafe { hex_option(options, b"key\0") }?;
            let iv = unsafe { hex_option(options, b"iv\0") }?;
            let aes = AesReader::new(raw, key, iv);
            key.fill(0);
            Source::Aes(aes?)
        } else {
            Source::Http(raw)
        };
        let seekable = source.seekable();
        let state = Box::new(IoState {
            broker: NonNull::from(broker),
            source,
            delivered: 0,
            prefix: Vec::with_capacity(512),
            manifest: false,
        });
        let buffer = unsafe { ffi::av_malloc(IO_BYTES) }.cast::<u8>();
        if buffer.is_null() {
            return Err(DemuxError::Invalid("AVIO buffer allocation"));
        }
        let state = Box::into_raw(state);
        let io = unsafe {
            ffi::avio_alloc_context(
                buffer,
                IO_BYTES as i32,
                0,
                state.cast(),
                Some(read_io),
                None,
                Some(seek_io),
            )
        };
        if io.is_null() {
            unsafe {
                ffi::av_free(buffer.cast());
                drop(Box::from_raw(state));
            }
            return Err(DemuxError::Invalid("AVIO allocation"));
        }
        unsafe {
            (*io).seekable = if seekable {
                ffi::AVIO_SEEKABLE_NORMAL as i32
            } else {
                0
            };
            *out = io;
        }
        broker.io.borrow_mut().insert(io as usize, state);
        Ok(())
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => broker.error(error),
        Err(_) => broker.error(DemuxError::Invalid("IO callback panic")),
    }
}
unsafe extern "C" fn close_io(
    format: *mut ffi::AVFormatContext,
    io: *mut ffi::AVIOContext,
) -> c_int {
    if format.is_null() || io.is_null() || unsafe { (*format).opaque.is_null() } {
        return EINVAL;
    }
    let broker = unsafe { &*(*format).opaque.cast::<Broker>() };
    let state = broker.io.borrow_mut().remove(&(io as usize));
    if let Some(state) = state {
        unsafe { free_io(io, state) };
        0
    } else {
        EINVAL
    }
}
unsafe fn free_io(mut io: *mut ffi::AVIOContext, state: *mut IoState) {
    unsafe {
        ffi::av_free((*io).buffer.cast());
        (*io).buffer = ptr::null_mut();
        ffi::avio_context_free(&mut io);
        drop(Box::from_raw(state));
    }
}
unsafe extern "C" fn read_io(opaque: *mut c_void, buffer: *mut u8, capacity: c_int) -> c_int {
    if opaque.is_null() || buffer.is_null() || capacity <= 0 {
        return EINVAL;
    }
    let state = unsafe { &mut *opaque.cast::<IoState>() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let output =
            unsafe { std::slice::from_raw_parts_mut(buffer, (capacity as usize).min(IO_BYTES)) };
        state.read(output)
    }));
    match result {
        Ok(Ok(0)) => AVERROR_EOF,
        Ok(Ok(count)) => count as i32,
        Ok(Err(error)) => unsafe { state.broker.as_ref() }.error(error),
        Err(_) => {
            unsafe { state.broker.as_ref() }.error(DemuxError::Invalid("read callback panic"))
        }
    }
}
unsafe extern "C" fn seek_io(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
    if opaque.is_null() {
        return EINVAL as i64;
    }
    let state = unsafe { &mut *opaque.cast::<IoState>() };
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| state.seek(offset, whence)));
    match result {
        Ok(Ok(position)) => position,
        // FFmpeg legitimately probes unknown lengths/non-seekable streams.
        // Do not turn an optional ENOSYS probe into a later playback failure.
        Ok(Err(DemuxError::Unsupported(_))) => ENOSYS as i64,
        Ok(Err(error)) => unsafe { state.broker.as_ref() }.error(error) as i64,
        Err(_) => {
            unsafe { state.broker.as_ref() }.error(DemuxError::Invalid("seek callback panic"))
                as i64
        }
    }
}
unsafe fn option_i64(
    options: *mut *mut ffi::AVDictionary,
    name: &'static [u8],
) -> Result<Option<i64>> {
    let Some(value) = (unsafe { option(options, name) })? else {
        return Ok(None);
    };
    value
        .parse()
        .map(Some)
        .map_err(|_| DemuxError::Invalid("integer IO option"))
}
unsafe fn option(
    options: *mut *mut ffi::AVDictionary,
    name: &'static [u8],
) -> Result<Option<String>> {
    if options.is_null() {
        return Ok(None);
    }
    let entry = unsafe { ffi::av_dict_get(*options, name.as_ptr().cast(), ptr::null(), 0) };
    if entry.is_null() {
        return Ok(None);
    }
    let value = unsafe { CStr::from_ptr((*entry).value) }
        .to_str()
        .map_err(|_| DemuxError::Invalid("IO option UTF8"))?;
    if value.len() > 256 {
        return Err(DemuxError::Invalid("IO option length"));
    }
    Ok(Some(value.to_owned()))
}
unsafe fn hex_option(
    options: *mut *mut ffi::AVDictionary,
    name: &'static [u8],
) -> Result<[u8; 16]> {
    let value =
        unsafe { option(options, name) }?.ok_or(DemuxError::Invalid("missing AES key/IV"))?;
    if value.len() != 32 {
        return Err(DemuxError::Invalid("AES key/IV length"));
    }
    let mut result = [0; 16];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let digit = |byte: u8| -> Result<u8> {
            match byte {
                b'0'..=b'9' => Ok(byte - b'0'),
                b'a'..=b'f' => Ok(byte - b'a' + 10),
                b'A'..=b'F' => Ok(byte - b'A' + 10),
                _ => Err(DemuxError::Invalid("AES hex")),
            }
        };
        result[index] = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Ok(result)
}

struct IoState {
    broker: NonNull<Broker>,
    source: Source,
    delivered: i64,
    prefix: Vec<u8>,
    manifest: bool,
}
impl IoState {
    fn read(&mut self, output: &mut [u8]) -> Result<usize> {
        unsafe { self.broker.as_ref() }.check()?;
        let count = self.source.read(output)?;
        if self.prefix.len() < 512 {
            // Sniff the first non-whitespace prefix across arbitrarily short
            // reads, including a split UTF-8 BOM. Do not let long XML whitespace
            // make an extensionless manifest evade the manifest budget.
            for byte in output[..count].iter().copied() {
                if self.prefix.len() == 512 {
                    break;
                }
                if self.prefix.is_empty() && byte.is_ascii_whitespace() {
                    continue;
                }
                self.prefix.push(byte);
                if self.prefix.as_slice() == [0xef, 0xbb, 0xbf] {
                    self.prefix.clear();
                }
            }
            self.manifest |= self.prefix.starts_with(b"#EXTM3U") || self.prefix.starts_with(b"<");
        }
        self.delivered = self
            .delivered
            .checked_add(count as i64)
            .ok_or(DemuxError::Invalid("IO length overflow"))?;
        if (self.manifest || self.source.manifest() || self.prefix.is_empty())
            && self.delivered > MAX_MANIFEST
        {
            return Err(DemuxError::Unsupported("manifest byte budget"));
        }
        unsafe { self.broker.as_ref() }.check()?;
        Ok(count)
    }
    fn seek(&mut self, offset: i64, whence: i32) -> Result<i64> {
        unsafe { self.broker.as_ref() }.check()?;
        if whence & ffi::AVSEEK_SIZE as i32 != 0 {
            return self
                .source
                .size()?
                .ok_or(DemuxError::Unsupported("unknown IO length"));
        }
        let whence = whence & !(ffi::AVSEEK_FORCE as i32);
        let position = match whence {
            0 => offset,
            1 => self
                .source
                .position()
                .checked_add(offset)
                .ok_or(DemuxError::Invalid("seek overflow"))?,
            2 => self
                .source
                .size()?
                .ok_or(DemuxError::Unsupported("unknown IO length"))?
                .checked_add(offset)
                .ok_or(DemuxError::Invalid("seek overflow"))?,
            _ => return Err(DemuxError::Invalid("seek whence")),
        };
        if position < 0 {
            return Err(DemuxError::Invalid("negative IO seek"));
        }
        self.source.seek(position)?;
        Ok(position)
    }
}
enum Source {
    Http(HttpReader),
    Aes(AesReader),
}
impl Source {
    fn read(&mut self, output: &mut [u8]) -> Result<usize> {
        match self {
            Self::Http(value) => value.read(output),
            Self::Aes(value) => value.read(output),
        }
    }
    fn seek(&mut self, position: i64) -> Result<()> {
        match self {
            Self::Http(value) => value.seek(position),
            Self::Aes(value) => value.seek(position),
        }
    }
    fn size(&mut self) -> Result<Option<i64>> {
        match self {
            Self::Http(value) => Ok(value.size),
            Self::Aes(value) => value.size(),
        }
    }
    fn position(&self) -> i64 {
        match self {
            Self::Http(value) => value.position,
            Self::Aes(value) => value.position,
        }
    }
    fn seekable(&self) -> bool {
        match self {
            Self::Http(value) => value.ranges,
            Self::Aes(value) => value.inner.ranges,
        }
    }
    fn manifest(&self) -> bool {
        match self {
            Self::Http(value) => value.manifest,
            Self::Aes(_) => false,
        }
    }
}

struct HttpReader {
    broker: NonNull<Broker>,
    url: String,
    base: i64,
    end: Option<i64>,
    position: i64,
    size: Option<i64>,
    remaining: Option<i64>,
    ranges: bool,
    etag: Option<String>,
    manifest: bool,
    body: Box<dyn Read>,
}
impl HttpReader {
    fn open(
        broker_ptr: NonNull<Broker>,
        mut url: String,
        base: i64,
        end: Option<i64>,
        position: i64,
        identity: Option<&str>,
    ) -> Result<Self> {
        let broker = unsafe { broker_ptr.as_ref() };
        let physical = base
            .checked_add(position)
            .ok_or(DemuxError::Invalid("range offset overflow"))?;
        if base < 0 || position < 0 || end.is_some_and(|end| physical > end) {
            return Err(DemuxError::Invalid("range offset"));
        }
        let requested_end = physical
            .checked_add(HTTP_WINDOW - 1)
            .unwrap_or(i64::MAX)
            .min(end.map_or(i64::MAX, |end| end - 1));
        for _ in 0..=5 {
            broker.request()?;
            let mut headers = if url_origin(&url)? == broker.root_origin {
                broker.headers.clone()
            } else {
                Headers::new()
            };
            headers
                .set("accept-encoding", "identity")
                .map_err(|_| DemuxError::Invalid("HTTP header"))?;
            if let Some(etag) = identity {
                headers
                    .set("if-match", etag)
                    .map_err(|_| DemuxError::Invalid("ETag"))?;
            }
            let range = ByteRange::new(physical as u64, Some(requested_end as u64))
                .map_err(|_| DemuxError::Invalid("HTTP range"))?;
            let request = Request::builder(&url)
                .map_err(|_| DemuxError::Invalid("HTTP URL"))?
                .headers(headers)
                .map_err(|_| DemuxError::Invalid("HTTP headers"))?
                .range(range)
                .max_response_body_bytes(HTTP_WINDOW as usize)
                .cancellation_token(broker.cancellation.clone())
                .build()
                .map_err(|_| DemuxError::Invalid("HTTP request"))?;
            let mut transport = broker.transport.clone();
            let response = transport.send(&request).map_err(|_| {
                if broker.cancellation.is_cancelled() {
                    DemuxError::Cancelled
                } else {
                    DemuxError::Network
                }
            })?;
            broker.check()?;
            if matches!(response.status(), 301 | 302 | 303 | 307 | 308) {
                let location = header(response.headers(), "location")?
                    .ok_or(DemuxError::Invalid("redirect location"))?;
                url = redirect_url(&url, location)?;
                continue;
            }
            if matches!(response.status(), 412 | 416) {
                return Err(DemuxError::Invalid(
                    "HTTP representation changed or invalid range",
                ));
            }
            if !matches!(response.status(), 200 | 206) {
                return Err(DemuxError::Network);
            }
            if header(response.headers(), "content-encoding")?
                .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
            {
                return Err(DemuxError::Unsupported("encoded HTTP byte representation"));
            }
            let ranges = response.status() == 206;
            let (total, remaining) = if ranges {
                let (start, stop, total) = parse_range(
                    header(response.headers(), "content-range")?
                        .ok_or(DemuxError::Invalid("missing Content-Range"))?,
                )?;
                if start != physical || stop != requested_end.min(total - 1) {
                    return Err(DemuxError::Invalid("different HTTP byte range"));
                }
                (Some(total), Some(stop - start + 1))
            } else {
                if physical != 0 || base != 0 || end.is_some() {
                    return Err(DemuxError::Unsupported(
                        "server ignored required byte range",
                    ));
                }
                let length = header(response.headers(), "content-length")?
                    .map(decimal)
                    .transpose()?;
                (length, length)
            };
            if let Some(length) = header(response.headers(), "content-length")? {
                if Some(decimal(length)?) != remaining {
                    return Err(DemuxError::Invalid("HTTP body length differs from range"));
                }
            }
            let etag = header(response.headers(), "etag")?
                .map(strong_tag)
                .transpose()?
                .flatten();
            if identity.is_some_and(|value| etag.as_deref() != Some(value)) {
                return Err(DemuxError::Invalid("HTTP ETag changed"));
            }
            let size = total.map(|value| end.unwrap_or(value).min(value) - base);
            if size.is_some_and(|size| size < 0 || position > size) {
                return Err(DemuxError::Invalid("HTTP slice length"));
            }
            let path = url.split('?').next().unwrap_or(&url).to_ascii_lowercase();
            let mime = header(response.headers(), "content-type")?
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            let manifest = path.ends_with(".m3u8")
                || path.ends_with(".mpd")
                || mime.contains("mpegurl")
                || mime.eq_ignore_ascii_case("application/dash+xml");
            if manifest && size.is_some_and(|size| size > MAX_MANIFEST) {
                return Err(DemuxError::Unsupported("manifest byte budget"));
            }
            return Ok(Self {
                broker: broker_ptr,
                url,
                base,
                end,
                position,
                size,
                remaining,
                ranges,
                etag,
                manifest,
                body: response.into_reader(),
            });
        }
        Err(DemuxError::Unsupported("redirect hop limit"))
    }
    fn read(&mut self, output: &mut [u8]) -> Result<usize> {
        unsafe { self.broker.as_ref() }.check()?;
        if output.is_empty() {
            return Ok(0);
        }
        if self.remaining == Some(0) {
            if self.ranges && self.size.is_some_and(|size| self.position < size) {
                self.seek(self.position)?;
            } else {
                return Ok(0);
            }
        }
        let count = output
            .len()
            .min(self.remaining.map_or(output.len(), |value| {
                value.max(0).min(output.len() as i64) as usize
            }));
        let read = self
            .body
            .read(&mut output[..count])
            .map_err(|_| DemuxError::Network)?;
        unsafe { self.broker.as_ref() }.check()?;
        if read == 0 && self.remaining.is_some_and(|value| value > 0) {
            return Err(DemuxError::Invalid("truncated HTTP media body"));
        }
        self.position = self
            .position
            .checked_add(read as i64)
            .ok_or(DemuxError::Invalid("HTTP position overflow"))?;
        if let Some(remaining) = &mut self.remaining {
            *remaining -= read as i64;
        }
        Ok(read)
    }
    fn seek(&mut self, position: i64) -> Result<()> {
        if position < 0 || self.size.is_some_and(|size| position > size) {
            return Err(DemuxError::Invalid("HTTP seek range"));
        }
        if !self.ranges && position != 0 {
            return Err(DemuxError::Unsupported("non-range HTTP seek"));
        }
        if self.size == Some(position) {
            self.position = position;
            self.remaining = Some(0);
            self.body = Box::new(io::empty());
            return Ok(());
        }
        let replacement = Self::open(
            self.broker,
            self.url.clone(),
            self.base,
            self.end,
            position,
            self.etag.as_deref(),
        )?;
        if self.size.is_some() && self.size != replacement.size {
            return Err(DemuxError::Invalid("HTTP size changed"));
        }
        *self = replacement;
        Ok(())
    }
    fn fork(&self, position: i64) -> Result<Self> {
        if !self.ranges {
            return Err(DemuxError::Unsupported(
                "encrypted length query needs byte ranges",
            ));
        }
        let value = Self::open(
            self.broker,
            self.url.clone(),
            self.base,
            self.end,
            position,
            self.etag.as_deref(),
        )?;
        if self.size != value.size {
            return Err(DemuxError::Invalid("HTTP size changed"));
        }
        Ok(value)
    }
    fn block(&mut self) -> Result<Option<[u8; 16]>> {
        let mut result = [0; 16];
        let mut count = 0;
        while count < result.len() {
            let read = self.read(&mut result[count..])?;
            if read == 0 {
                return if count == 0 {
                    Ok(None)
                } else {
                    Err(DemuxError::Invalid("partial encrypted AES block"))
                };
            }
            count += read;
        }
        Ok(Some(result))
    }
}

/// CBC holds the last plaintext block until EOF so PKCS#7 padding is never
/// emitted. Random seeks reopen from the original IV and discard a bounded
/// plaintext prefix; larger encrypted seeks are explicitly unsupported.
struct AesReader {
    inner: HttpReader,
    aes: NonNull<ffi::AVAES>,
    original_iv: [u8; 16],
    iv: [u8; 16],
    tail: Option<[u8; 16]>,
    ready: [u8; 16],
    ready_at: usize,
    ready_len: usize,
    finished: bool,
    position: i64,
    plain_size: Option<i64>,
}
impl AesReader {
    fn new(inner: HttpReader, mut key: [u8; 16], iv: [u8; 16]) -> Result<Self> {
        let aes = NonNull::new(unsafe { ffi::av_aes_alloc() })
            .ok_or(DemuxError::Invalid("AES allocation"))?;
        let code = unsafe { ffi::av_aes_init(aes.as_ptr(), key.as_ptr(), 128, 1) };
        key.fill(0);
        if code < 0 {
            unsafe { ffi::av_free(aes.as_ptr().cast()) };
            return Err(DemuxError::Media(code));
        }
        Ok(Self {
            inner,
            aes,
            original_iv: iv,
            iv,
            tail: None,
            ready: [0; 16],
            ready_at: 0,
            ready_len: 0,
            finished: false,
            position: 0,
            plain_size: None,
        })
    }
    fn decrypt(&self, input: &[u8; 16], iv: &mut [u8; 16]) -> [u8; 16] {
        let mut output = [0; 16];
        unsafe {
            ffi::av_aes_crypt(
                self.aes.as_ptr(),
                output.as_mut_ptr(),
                input.as_ptr(),
                1,
                iv.as_mut_ptr(),
                1,
            )
        };
        output
    }
    fn read(&mut self, output: &mut [u8]) -> Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let mut count = 0;
        while count < output.len() {
            if self.ready_at < self.ready_len {
                let copy = (self.ready_len - self.ready_at).min(output.len() - count);
                output[count..count + copy]
                    .copy_from_slice(&self.ready[self.ready_at..self.ready_at + copy]);
                self.ready_at += copy;
                count += copy;
                continue;
            }
            if self.finished {
                break;
            }
            let block = self.inner.block()?;
            if let Some(block) = block {
                let mut iv = self.iv;
                let plain = self.decrypt(&block, &mut iv);
                self.iv = iv;
                if let Some(previous) = self.tail.replace(plain) {
                    self.ready = previous;
                    self.ready_at = 0;
                    self.ready_len = 16;
                }
            } else {
                let tail = self
                    .tail
                    .take()
                    .ok_or(DemuxError::Invalid("empty encrypted stream"))?;
                let padding = padding(&tail)?;
                self.ready = tail;
                self.ready_at = 0;
                self.ready_len = 16 - padding;
                self.finished = true;
            }
        }
        self.position = self
            .position
            .checked_add(count as i64)
            .ok_or(DemuxError::Invalid("AES position overflow"))?;
        if self.finished && self.ready_at == self.ready_len {
            self.plain_size = Some(self.position);
        }
        Ok(count)
    }
    fn size(&mut self) -> Result<Option<i64>> {
        if self.plain_size.is_some() {
            return Ok(self.plain_size);
        }
        let Some(length) = self.inner.size else {
            return Ok(None);
        };
        if length < 16 || length % 16 != 0 {
            return Err(DemuxError::Invalid("AES ciphertext length"));
        }
        let mut reader = self.inner.fork((length - 32).max(0))?;
        let (mut iv, last) = if length == 16 {
            (
                self.original_iv,
                reader.block()?.ok_or(DemuxError::Invalid("AES tail"))?,
            )
        } else {
            (
                reader
                    .block()?
                    .ok_or(DemuxError::Invalid("AES previous block"))?,
                reader.block()?.ok_or(DemuxError::Invalid("AES tail"))?,
            )
        };
        self.plain_size = Some(length - padding(&self.decrypt(&last, &mut iv))? as i64);
        Ok(self.plain_size)
    }
    fn seek(&mut self, position: i64) -> Result<()> {
        if position < 0 || position > MAX_AES_SEEK {
            return Err(DemuxError::Unsupported(
                "AES plaintext seek exceeds 32 MiB bounded replay",
            ));
        }
        if self.plain_size.is_some_and(|size| position > size) {
            return Err(DemuxError::Invalid("AES seek beyond EOF"));
        }
        self.inner.seek(0)?;
        self.iv = self.original_iv;
        self.tail = None;
        self.ready_at = 0;
        self.ready_len = 0;
        self.finished = false;
        self.position = 0;
        let mut discard = [0; IO_BYTES];
        while self.position < position {
            let count = (position - self.position).min(IO_BYTES as i64) as usize;
            if self.read(&mut discard[..count])? == 0 {
                return Err(DemuxError::Invalid("AES seek beyond EOF"));
            }
        }
        Ok(())
    }
}
impl Drop for AesReader {
    fn drop(&mut self) {
        unsafe { ffi::av_free(self.aes.as_ptr().cast()) };
        self.iv.fill(0);
        self.original_iv.fill(0);
        self.ready.fill(0);
    }
}
fn padding(block: &[u8; 16]) -> Result<usize> {
    let padding = block[15] as usize;
    if !(1..=16).contains(&padding)
        || block[16 - padding..]
            .iter()
            .any(|byte| *byte as usize != padding)
    {
        return Err(DemuxError::Invalid("AES PKCS#7 padding"));
    }
    Ok(padding)
}

fn header<'a>(headers: &'a Headers, name: &str) -> Result<Option<&'a str>> {
    let mut values = headers
        .iter()
        .filter(|value| value.name().eq_ignore_ascii_case(name));
    let first = values.next().map(|value| value.value());
    if values.next().is_some() {
        return Err(DemuxError::Invalid("duplicate HTTP header"));
    }
    Ok(first)
}
fn strong_tag(value: &str) -> Result<Option<String>> {
    let tag = value.strip_prefix("W/").unwrap_or(value);
    if tag.len() < 2
        || !tag.starts_with('"')
        || !tag.ends_with('"')
        || tag.as_bytes()[1..tag.len() - 1]
            .iter()
            .any(|byte| *byte < 0x21 || *byte == b'"' || *byte == 0x7f)
    {
        return Err(DemuxError::Invalid("HTTP ETag syntax"));
    }
    Ok((tag == value).then(|| value.to_owned()))
}
fn decimal(value: &str) -> Result<i64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(DemuxError::Invalid("HTTP length integer"));
    }
    value
        .parse()
        .map_err(|_| DemuxError::Invalid("HTTP length overflow"))
}
fn parse_range(value: &str) -> Result<(i64, i64, i64)> {
    let (unit, value) = value
        .split_once(' ')
        .ok_or(DemuxError::Invalid("Content-Range unit"))?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(DemuxError::Invalid("Content-Range unit"));
    }
    let (span, total) = value
        .split_once('/')
        .ok_or(DemuxError::Invalid("Content-Range total"))?;
    let (start, stop) = span
        .split_once('-')
        .ok_or(DemuxError::Invalid("Content-Range span"))?;
    let (start, stop, total) = (decimal(start)?, decimal(stop)?, decimal(total)?);
    if start > stop || stop >= total {
        return Err(DemuxError::Invalid("Content-Range bounds"));
    }
    Ok((start, stop, total))
}
fn validate_headers(headers: &Headers) -> Result<()> {
    for value in headers {
        if [
            "range",
            "if-range",
            "if-match",
            "host",
            "content-length",
            "transfer-encoding",
        ]
        .contains(&value.name())
        {
            return Err(DemuxError::Invalid("caller header conflicts with IO"));
        }
    }
    Ok(())
}
fn url_origin(url: &str) -> Result<String> {
    ValidatedUrl::new(url).map_err(|_| DemuxError::Invalid("HTTP URL"))?;
    let (scheme, rest) = url
        .split_once("://")
        .ok_or(DemuxError::Invalid("HTTP scheme"))?;
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .ok_or(DemuxError::Invalid("HTTP authority"))?;
    let authority = authority.to_ascii_lowercase();
    let (host, port) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or(DemuxError::Invalid("IPv6 authority"))?;
        (
            &authority[..=close],
            authority[close + 1..].strip_prefix(':'),
        )
    } else {
        authority
            .rsplit_once(':')
            .map_or((authority.as_str(), None), |(host, port)| {
                (host, Some(port))
            })
    };
    let port = port
        .map(|port| {
            port.parse::<u16>()
                .map_err(|_| DemuxError::Invalid("HTTP port"))
        })
        .transpose()?
        .unwrap_or(if scheme.eq_ignore_ascii_case("https") {
            443
        } else {
            80
        });
    Ok(format!("{}://{host}:{port}", scheme.to_ascii_lowercase()))
}
fn redirect_url(base: &str, location: &str) -> Result<String> {
    if location.len() > 8192 || location.contains('#') {
        return Err(DemuxError::Invalid("redirect URL length/fragment"));
    }
    let (scheme, rest) = base
        .split_once("://")
        .ok_or(DemuxError::Invalid("redirect base"))?;
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let root = format!("{scheme}://{}", &rest[..authority_end]);
    let value = if location.contains("://") {
        location.to_owned()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{root}{location}")
    } else if location.starts_with('?') {
        format!("{}{location}", base.split('?').next().unwrap_or(base))
    } else {
        let path = rest[authority_end..].split('?').next().unwrap_or("");
        let parent = path.rsplit_once('/').map_or("/", |(parent, _)| parent);
        let joined = format!("{parent}/{location}");
        let (path, query) = joined
            .split_once('?')
            .map_or((joined.as_str(), None), |(path, query)| (path, Some(query)));
        let mut parts = Vec::new();
        for part in path.split('/') {
            match part {
                "." => {}
                ".." => {
                    parts.pop();
                }
                _ => parts.push(part),
            }
        }
        let path = parts.join("/");
        format!(
            "{root}{}{}",
            if path.starts_with('/') {
                path
            } else {
                format!("/{path}")
            },
            query.map_or(String::new(), |query| format!("?{query}"))
        )
    };
    let old_scheme = scheme.to_ascii_lowercase();
    let new_origin = url_origin(&value)?;
    if old_scheme == "https" && new_origin.starts_with("http://") {
        return Err(DemuxError::Unsupported("HTTPS redirect downgrade"));
    }
    Ok(value)
}
