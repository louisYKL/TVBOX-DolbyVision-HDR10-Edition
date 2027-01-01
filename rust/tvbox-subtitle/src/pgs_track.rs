//! Indexed SUP display sets. Compressed fragments reference one bounded source
//! buffer; palettes are immutable snapshots; only selected frames are decoded.
use crate::timeline::{presentation_times, IntervalIndex, SelectError};
use crate::{Generation, Timeline, MAX_CUES, MAX_INPUT_BYTES};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    ops::Range,
};

pub const MAX_BITMAP_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_CACHED_FRAMES: usize = 2;
pub const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SEGMENTS: usize = 100_000;
pub const MAX_PALETTE_VERSIONS: usize = 4096;
pub const MAX_OBJECT_VERSIONS: usize = 65_536;
pub const MAX_PENDING_OBJECTS: usize = 64;
pub const MAX_OBJECTS_PER_FRAME: usize = 2;
pub const MAX_DIMENSION: u16 = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PgsError {
    InputTooLarge,
    InvalidHeader,
    TruncatedSegment,
    UnsupportedSegment(u8),
    UnsupportedCompression,
    InvalidComposition,
    InvalidPalette,
    InvalidObject,
    InvalidWindow,
    MissingPalette,
    MissingObject,
    MissingWindow,
    IncompleteObject,
    MissingEnd,
    NonMonotonicTimestamp,
    InvalidRle,
    SegmentLimit,
    FrameLimit,
    ObjectLimit,
    PaletteLimit,
    MemoryLimit,
    NoFrames,
    InvalidFrame,
    StaleGeneration,
}
impl fmt::Display for PgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSegment(kind) => write!(f, "unsupported PGS segment 0x{kind:02x}"),
            _ => f.write_str(match self {
                Self::InputTooLarge => "PGS source exceeds 8 MiB",
                Self::InvalidHeader => "invalid SUP segment header",
                Self::TruncatedSegment => "truncated PGS segment",
                Self::UnsupportedCompression => {
                    "compressed PGS packets require an external decompressor"
                }
                Self::InvalidComposition => "invalid PGS composition",
                Self::InvalidPalette => "invalid PGS palette",
                Self::InvalidObject => "invalid PGS object bounds or fragment",
                Self::InvalidWindow => "invalid PGS window",
                Self::MissingPalette => "PGS composition references a missing palette",
                Self::MissingObject => "PGS composition references a missing object",
                Self::MissingWindow => "PGS composition references a missing window",
                Self::IncompleteObject => "incomplete PGS object fragments",
                Self::MissingEnd => "PGS display set lacks END",
                Self::NonMonotonicTimestamp => "non-monotonic PGS composition time",
                Self::InvalidRle => "malformed PGS RLE",
                Self::SegmentLimit => "PGS segment count limit exceeded",
                Self::FrameLimit => "PGS frame count limit exceeded",
                Self::ObjectLimit => "PGS object count limit exceeded",
                Self::PaletteLimit => "PGS palette count limit exceeded",
                Self::MemoryLimit => "PGS memory bound exceeded",
                Self::NoFrames => "PGS contains no bitmap frames",
                Self::InvalidFrame => "invalid PGS frame index",
                Self::StaleGeneration => "PGS generation is stale",
                Self::UnsupportedSegment(_) => "unsupported PGS segment",
            }),
        }
    }
}
impl std::error::Error for PgsError {}
impl From<SelectError> for PgsError {
    fn from(e: SelectError) -> Self {
        match e {
            SelectError::StaleGeneration => Self::StaleGeneration,
            SelectError::CueLimitExceeded => Self::FrameLimit,
            SelectError::InvalidInterval => Self::InvalidComposition,
            SelectError::ArenaFull => Self::FrameLimit,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}
impl Rect {
    fn right(self) -> u32 {
        self.x as u32 + self.width as u32
    }
    fn bottom(self) -> u32 {
        self.y as u32 + self.height as u32
    }
    fn valid_in(self, width: u16, height: u16) -> bool {
        self.width != 0
            && self.height != 0
            && self.right() <= width as u32
            && self.bottom() <= height as u32
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameObject {
    pub object_id: u16,
    pub object_version: u8,
    pub window_id: u8,
    pub forced: bool,
    /// Object-local source crop after window/canvas clipping.
    pub source: Rect,
    /// Script/canvas destination rectangle.
    pub destination: Rect,
    pub window: Rect,
    object_index: usize,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub start_ms: u64,
    pub end_ms: u64,
    pub canvas_width: u16,
    pub canvas_height: u16,
    pub composition_number: u16,
    pub palette_id: u8,
    pub palette_version: u8,
    pub objects: Vec<FrameObject>,
    palette_index: usize,
}
/// Premultiplied RGBA_8888 pixels. The crop/destination rectangles preserve
/// native PGS placement; an overlay need not allocate a cropped bitmap.
#[derive(Clone, Copy, Debug)]
pub struct BitmapPlaneDto<'a> {
    pub object_id: u16,
    pub object_version: u8,
    pub width: u16,
    pub height: u16,
    pub stride: usize,
    pub pixels: &'a [u8],
    pub source: Rect,
    pub destination: Rect,
    pub window: Rect,
    pub forced: bool,
}
/// Valid until the next mutable track operation. Iterating planes borrows cached
/// pixels and does not clone full frames or allocate a per-tick DTO vector.
#[derive(Debug)]
pub struct BitmapFrameDto<'a> {
    pub generation: Generation,
    pub start_ms: u64,
    pub end_ms: u64,
    pub canvas_width: u16,
    pub canvas_height: u16,
    pub composition_number: u16,
    frame: &'a Frame,
    decoded: &'a DecodedFrame,
}
impl<'a> BitmapFrameDto<'a> {
    pub fn plane_count(&self) -> usize {
        self.frame.objects.len()
    }
    pub fn planes(&self) -> impl ExactSizeIterator<Item = BitmapPlaneDto<'a>> + 'a {
        self.frame
            .objects
            .iter()
            .zip(&self.decoded.planes)
            .map(|(object, plane)| BitmapPlaneDto {
                object_id: object.object_id,
                object_version: object.object_version,
                width: plane.width,
                height: plane.height,
                stride: plane.width as usize * 4,
                pixels: &plane.pixels,
                source: object.source,
                destination: object.destination,
                window: object.window,
                forced: object.forced,
            })
    }
}
#[derive(Debug)]
struct Object {
    id: u16,
    version: u8,
    width: u16,
    height: u16,
    fragments: Vec<Range<usize>>,
    colors_used: [u64; 4],
}
impl Object {
    fn bitmap_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }
}
#[derive(Debug)]
struct Palette {
    version: u8,
    colors: Box<[u32; 256]>,
    defined: [u64; 4],
}
#[derive(Debug)]
struct PendingObject {
    object: Object,
    expected: usize,
    received: usize,
}
#[derive(Clone, Copy, Debug)]
struct CompositionObject {
    id: u16,
    window: u8,
    forced: bool,
    x: u16,
    y: u16,
    crop: Option<Rect>,
}
#[derive(Debug)]
struct Composition {
    time: u64,
    width: u16,
    height: u16,
    number: u16,
    palette: u8,
    objects: Vec<CompositionObject>,
}
#[derive(Debug)]
struct DecodedPlane {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}
#[derive(Debug)]
struct DecodedFrame {
    index: usize,
    planes: Vec<DecodedPlane>,
    bytes: usize,
}

/// Load a complete uncompressed Blu-ray SUP file (PG + PTS/DTS + type/length).
/// Raw demuxed packets can be loaded with [`Track::load_packets`]. No glyph or
/// video decoder, Java bitmap, libass, or external dependency is involved.
#[derive(Debug)]
pub struct Track {
    source: Box<[u8]>,
    objects: Vec<Object>,
    palettes: Vec<Palette>,
    frames: Vec<Frame>,
    index: IntervalIndex,
    timeline: Timeline,
    cache: VecDeque<DecodedFrame>,
    cached_bytes: usize,
}
impl Track {
    pub fn load(input: &[u8], timeline: Timeline) -> Result<Self, PgsError> {
        if input.len() > MAX_INPUT_BYTES {
            return Err(PgsError::InputTooLarge);
        }
        if input.first() == Some(&0x78) {
            return Err(PgsError::UnsupportedCompression);
        }
        let mut parser = Parser::new(input);
        let mut offset = 0;
        while offset < input.len() {
            let header = input
                .get(offset..offset + 13)
                .ok_or(PgsError::TruncatedSegment)?;
            if &header[..2] != b"PG" {
                return Err(PgsError::InvalidHeader);
            }
            let pts = u32::from_be_bytes(
                header[2..6]
                    .try_into()
                    .map_err(|_| PgsError::InvalidHeader)?,
            );
            let kind = header[10];
            let length = u16::from_be_bytes([header[11], header[12]]) as usize;
            let start = offset + 13;
            let end = start
                .checked_add(length)
                .ok_or(PgsError::TruncatedSegment)?;
            let payload = input.get(start..end).ok_or(PgsError::TruncatedSegment)?;
            parser.segment(pts, kind, payload, start)?;
            offset = end;
        }
        parser.finish(timeline)
    }
    /// Load native demuxed packets. Each packet contains type:u8, length:u16 BE,
    /// payload segments and an explicit 90 kHz PTS. Packets are copied once into
    /// a bounded buffer; ODS fragments still decode without concatenation.
    pub fn load_packets(packets: &[Packet<'_>], timeline: Timeline) -> Result<Self, PgsError> {
        let mut total = 0usize;
        for packet in packets {
            total = total
                .checked_add(packet.data.len())
                .ok_or(PgsError::InputTooLarge)?;
            if total > MAX_INPUT_BYTES {
                return Err(PgsError::InputTooLarge);
            }
        }
        let mut source = Vec::with_capacity(total);
        for packet in packets {
            source.extend_from_slice(packet.data);
        }
        let mut parser = Parser::new(&source);
        let mut base = 0;
        for packet in packets {
            if packet.data.first() == Some(&0x78) {
                return Err(PgsError::UnsupportedCompression);
            }
            let mut offset = 0;
            while offset < packet.data.len() {
                let header = packet
                    .data
                    .get(offset..offset + 3)
                    .ok_or(PgsError::TruncatedSegment)?;
                let length = u16::from_be_bytes([header[1], header[2]]) as usize;
                let start = offset + 3;
                let end = start
                    .checked_add(length)
                    .ok_or(PgsError::TruncatedSegment)?;
                let payload = packet
                    .data
                    .get(start..end)
                    .ok_or(PgsError::TruncatedSegment)?;
                parser.segment(packet.pts_90khz, header[0], payload, base + start)?;
                offset = end;
            }
            base += packet.data.len();
        }
        parser.finish(timeline)
    }
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }
    pub fn len(&self) -> usize {
        self.frames.len()
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
    pub fn timeline(&self) -> Timeline {
        self.timeline
    }
    pub fn set_timeline(&mut self, timeline: Timeline) {
        self.timeline = timeline;
    }
    pub fn source_bytes(&self) -> usize {
        self.source.len()
    }
    pub fn cached_frame_count(&self) -> usize {
        self.cache.len()
    }
    pub fn cached_bitmap_bytes(&self) -> usize {
        self.cached_bytes
    }
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.cached_bytes = 0;
    }
    pub fn metadata_bytes(&self) -> usize {
        metadata_bytes(&self.objects, &self.palettes, &self.frames)
            + self.index.storage_bytes()
            + (self.objects.capacity() - self.objects.len()) * std::mem::size_of::<Object>()
            + (self.palettes.capacity() - self.palettes.len()) * std::mem::size_of::<Palette>()
            + (self.frames.capacity() - self.frames.len()) * std::mem::size_of::<Frame>()
    }
    pub fn select_into(
        &self,
        position: u64,
        generation: Generation,
        out: &mut Vec<usize>,
    ) -> Result<(), PgsError> {
        self.index
            .select_into(position, self.timeline, generation, out)
            .map_err(Into::into)
    }
    pub fn render(
        &mut self,
        index: usize,
        generation: Generation,
    ) -> Result<BitmapFrameDto<'_>, PgsError> {
        if generation != self.timeline.generation {
            return Err(PgsError::StaleGeneration);
        }
        let frame = self.frames.get(index).ok_or(PgsError::InvalidFrame)?;
        if let Some(hit) = self.cache.iter().position(|f| f.index == index) {
            // Promote only the small owner record, never clone pixel buffers.
            if let Some(frame) = self.cache.remove(hit) {
                self.cache.push_back(frame);
            }
        } else {
            let required = frame
                .objects
                .iter()
                .try_fold(0usize, |n, o| {
                    n.checked_add(self.objects[o.object_index].bitmap_bytes())
                })
                .ok_or(PgsError::MemoryLimit)?;
            if required > MAX_BITMAP_BYTES {
                return Err(PgsError::MemoryLimit);
            }
            while self.cache.len() >= MAX_CACHED_FRAMES
                || self.cached_bytes + required > MAX_BITMAP_BYTES
            {
                if let Some(old) = self.cache.pop_front() {
                    self.cached_bytes -= old.bytes;
                } else {
                    break;
                }
            }
            let mut decoded = DecodedFrame {
                index,
                planes: Vec::with_capacity(frame.objects.len()),
                bytes: required,
            };
            let palette = &self.palettes[frame.palette_index].colors;
            for plane in &frame.objects {
                let object = &self.objects[plane.object_index];
                let mut pixels = Vec::new();
                pixels
                    .try_reserve_exact(object.bitmap_bytes())
                    .map_err(|_| PgsError::MemoryLimit)?;
                pixels.resize(object.bitmap_bytes(), 0);
                let input = object
                    .fragments
                    .iter()
                    .flat_map(|r| self.source[r.clone()].iter().copied());
                if !super::decode_rgba_iter(
                    input,
                    palette,
                    &mut pixels,
                    object.width as usize * 4,
                    object.width as usize,
                    object.height as usize,
                ) {
                    return Err(PgsError::InvalidRle);
                }
                decoded.planes.push(DecodedPlane {
                    width: object.width,
                    height: object.height,
                    pixels,
                });
            }
            self.cached_bytes += required;
            self.cache.push_back(decoded);
        }
        let decoded = self.cache.back().ok_or(PgsError::InvalidFrame)?;
        let (start_ms, end_ms) = presentation_times(frame.start_ms, frame.end_ms, self.timeline);
        Ok(BitmapFrameDto {
            generation,
            start_ms,
            end_ms,
            canvas_width: frame.canvas_width,
            canvas_height: frame.canvas_height,
            composition_number: frame.composition_number,
            frame,
            decoded,
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub pts_90khz: u32,
    pub data: &'a [u8],
}
pub fn parse_pgs_track(input: &[u8]) -> Result<Track, PgsError> {
    Track::load(input, Timeline::default())
}

fn metadata_bytes(objects: &[Object], palettes: &[Palette], frames: &[Frame]) -> usize {
    // Parser/track vector capacities are separately included by callers where needed.
    objects.len() * std::mem::size_of::<Object>()
        + palettes.len() * (std::mem::size_of::<Palette>() + 1024)
        + frames.len() * std::mem::size_of::<Frame>()
        + objects
            .iter()
            .map(|o| o.fragments.capacity() * std::mem::size_of::<Range<usize>>())
            .sum::<usize>()
        + frames
            .iter()
            .map(|f| f.objects.capacity() * std::mem::size_of::<FrameObject>())
            .sum::<usize>()
}
struct Parser<'a> {
    source: &'a [u8],
    objects: Vec<Object>,
    palettes: Vec<Palette>,
    frames: Vec<Frame>,
    latest_objects: BTreeMap<u16, usize>,
    latest_palettes: [Option<usize>; 256],
    pending_objects: BTreeMap<u16, PendingObject>,
    windows: [Option<Rect>; 256],
    has_windows: bool,
    composition: Option<Composition>,
    segments: usize,
    fragments: usize,
    last_pts: Option<u32>,
    pts_epoch: u64,
    last_time: Option<u64>,
}
impl<'a> Parser<'a> {
    fn new(source: &'a [u8]) -> Self {
        Self {
            source,
            objects: Vec::new(),
            palettes: Vec::new(),
            frames: Vec::new(),
            latest_objects: BTreeMap::new(),
            latest_palettes: [None; 256],
            pending_objects: BTreeMap::new(),
            windows: [None; 256],
            has_windows: false,
            composition: None,
            segments: 0,
            fragments: 0,
            last_pts: None,
            pts_epoch: 0,
            last_time: None,
        }
    }
    fn memory_check(&self) -> Result<(), PgsError> {
        // Constant-time conservative capacity accounting; rescanning all prior
        // frames/objects for every segment would make loading quadratic.
        let used = self.objects.capacity() * std::mem::size_of::<Object>()
            + self.palettes.capacity() * std::mem::size_of::<Palette>()
            + self.palettes.len() * 1024
            + self.frames.capacity() * std::mem::size_of::<Frame>()
            + self.frames.len() * MAX_OBJECTS_PER_FRAME * std::mem::size_of::<FrameObject>()
            + self.fragments * 4 * std::mem::size_of::<Range<usize>>()
            + self.pending_objects.len() * (std::mem::size_of::<PendingObject>() + 64)
            + self.latest_objects.len() * 64;
        if used > MAX_METADATA_BYTES {
            Err(PgsError::MemoryLimit)
        } else {
            Ok(())
        }
    }
    fn segment(
        &mut self,
        pts: u32,
        kind: u8,
        payload: &[u8],
        source_offset: usize,
    ) -> Result<(), PgsError> {
        if self.segments >= MAX_SEGMENTS {
            return Err(PgsError::SegmentLimit);
        }
        self.segments += 1;
        match kind {
            0x16 => self.pcs(pts, payload)?,
            0x14 => self.pds(payload)?,
            0x15 => self.ods(payload, source_offset)?,
            0x17 => self.wds(payload)?,
            0x80 => {
                if !payload.is_empty() {
                    return Err(PgsError::InvalidComposition);
                }
                self.end()?;
            }
            _ => return Err(PgsError::UnsupportedSegment(kind)),
        }
        self.memory_check()
    }
    fn time(&mut self, pts: u32) -> Result<u64, PgsError> {
        if let Some(last) = self.last_pts {
            if pts < last {
                if last - pts > (1u32 << 31) {
                    self.pts_epoch += 1u64 << 32;
                } else {
                    return Err(PgsError::NonMonotonicTimestamp);
                }
            }
        }
        self.last_pts = Some(pts);
        let time = (self.pts_epoch + pts as u64) / 90;
        if self.last_time.is_some_and(|last| time < last) {
            return Err(PgsError::NonMonotonicTimestamp);
        }
        self.last_time = Some(time);
        Ok(time)
    }
    fn pcs(&mut self, pts: u32, payload: &[u8]) -> Result<(), PgsError> {
        if self.composition.is_some() {
            return Err(PgsError::MissingEnd);
        }
        let mut r = Reader::new(payload);
        let width = r.u16()?;
        let height = r.u16()?;
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(PgsError::InvalidComposition);
        }
        let _frame_rate = r.u8()?;
        let number = r.u16()?;
        let state = r.u8()?;
        if !matches!(state, 0 | 0x40 | 0x80) {
            return Err(PgsError::InvalidComposition);
        }
        let update = r.u8()?;
        if update != 0 && update != 0x80 {
            return Err(PgsError::InvalidComposition);
        }
        let palette = r.u8()?;
        let count = r.u8()? as usize;
        if count > MAX_OBJECTS_PER_FRAME {
            return Err(PgsError::InvalidComposition);
        }
        if state == 0x80 {
            if !self.pending_objects.is_empty() {
                return Err(PgsError::IncompleteObject);
            }
            self.latest_objects.clear();
            self.latest_palettes.fill(None);
            self.windows.fill(None);
            self.has_windows = false;
        }
        let mut objects = Vec::with_capacity(count);
        for _ in 0..count {
            let id = r.u16()?;
            let window = r.u8()?;
            let flags = r.u8()?;
            if flags & !0xc0 != 0 {
                return Err(PgsError::InvalidComposition);
            }
            let x = r.u16()?;
            let y = r.u16()?;
            let crop = if flags & 0x80 != 0 {
                Some(r.rect()?)
            } else {
                None
            };
            objects.push(CompositionObject {
                id,
                window,
                forced: flags & 0x40 != 0,
                x,
                y,
                crop,
            });
        }
        r.finish(PgsError::InvalidComposition)?;
        let time = self.time(pts)?;
        // A clear composition terminates prior output too; no synthetic empty bitmap.
        if let Some(previous) = self.frames.last_mut() {
            previous.end_ms = time;
        }
        self.composition = Some(Composition {
            time,
            width,
            height,
            number,
            palette,
            objects,
        });
        Ok(())
    }
    fn pds(&mut self, payload: &[u8]) -> Result<(), PgsError> {
        if payload.len() < 2 || (payload.len() - 2) % 5 != 0 {
            return Err(PgsError::InvalidPalette);
        }
        if self.palettes.len() >= MAX_PALETTE_VERSIONS {
            return Err(PgsError::PaletteLimit);
        }
        let id = payload[0] as usize;
        let version = payload[1];
        let mut colors = self.latest_palettes[id]
            .map(|i| *self.palettes[i].colors)
            .unwrap_or([0; 256]);
        let mut defined = self.latest_palettes[id]
            .map(|i| self.palettes[i].defined)
            .unwrap_or([1, 0, 0, 0]);
        if payload.len() == 2 && self.latest_palettes[id].is_none() {
            return Err(PgsError::InvalidPalette);
        }
        let mut seen = [false; 256];
        for entry in payload[2..].chunks_exact(5) {
            let index = entry[0] as usize;
            if seen[index] {
                return Err(PgsError::InvalidPalette);
            }
            seen[index] = true;
            colors[index] = ycrcb_argb(entry[1], entry[2], entry[3], entry[4]);
            defined[index / 64] |= 1u64 << (index % 64);
        }
        self.latest_palettes[id] = Some(self.palettes.len());
        self.palettes.push(Palette {
            version,
            colors: Box::new(colors),
            defined,
        });
        Ok(())
    }
    fn ods(&mut self, payload: &[u8], source_offset: usize) -> Result<(), PgsError> {
        let mut r = Reader::new(payload);
        let id = r.u16()?;
        let version = r.u8()?;
        let flags = r.u8()?;
        if flags & !0xc0 != 0 {
            return Err(PgsError::InvalidObject);
        }
        if flags & 0x80 != 0 {
            if self.pending_objects.contains_key(&id) {
                return Err(PgsError::IncompleteObject);
            }
            if self.pending_objects.len() >= MAX_PENDING_OBJECTS {
                return Err(PgsError::ObjectLimit);
            }
            let length = r.u24()?;
            if length <= 4 || length > MAX_INPUT_BYTES {
                return Err(PgsError::InvalidObject);
            }
            let width = r.u16()?;
            let height = r.u16()?;
            if width == 0
                || height == 0
                || width > MAX_DIMENSION
                || height > MAX_DIMENSION
                || width as usize * height as usize * 4 > MAX_BITMAP_BYTES
            {
                return Err(PgsError::MemoryLimit);
            }
            self.pending_objects.insert(
                id,
                PendingObject {
                    object: Object {
                        id,
                        version,
                        width,
                        height,
                        fragments: Vec::new(),
                        colors_used: [0; 4],
                    },
                    expected: length - 4,
                    received: 0,
                },
            );
        }
        let pending = self
            .pending_objects
            .get_mut(&id)
            .ok_or(PgsError::IncompleteObject)?;
        if pending.object.version != version {
            return Err(PgsError::InvalidObject);
        }
        let fragment = r.remaining();
        if fragment.is_empty() {
            return Err(PgsError::InvalidObject);
        }
        pending.received = pending
            .received
            .checked_add(fragment.len())
            .ok_or(PgsError::InvalidObject)?;
        if pending.received > pending.expected {
            return Err(PgsError::InvalidObject);
        }
        pending
            .object
            .fragments
            .push(source_offset + r.offset..source_offset + payload.len());
        self.fragments += 1;
        if flags & 0x40 != 0 {
            if pending.received != pending.expected {
                return Err(PgsError::IncompleteObject);
            }
            if self.objects.len() >= MAX_OBJECT_VERSIONS {
                return Err(PgsError::ObjectLimit);
            }
            let mut pending = self
                .pending_objects
                .remove(&id)
                .ok_or(PgsError::IncompleteObject)?;
            // Validate syntax and collect palette dependencies once per object,
            // without allocating a pixel surface or rescanning on every frame.
            let input = pending
                .object
                .fragments
                .iter()
                .flat_map(|range| self.source[range.clone()].iter().copied());
            let mut used = [0u64; 4];
            if !super::walk_rle(
                input,
                pending.object.width as usize,
                pending.object.height as usize,
                |_, _, index| {
                    if let Some(index) = index {
                        used[index as usize / 64] |= 1u64 << (index % 64);
                    }
                },
            ) {
                return Err(PgsError::InvalidRle);
            }
            pending.object.colors_used = used;
            self.latest_objects.insert(id, self.objects.len());
            self.objects.push(pending.object);
        }
        Ok(())
    }
    fn wds(&mut self, payload: &[u8]) -> Result<(), PgsError> {
        let mut r = Reader::new(payload);
        let count = r.u8()? as usize;
        let mut windows = [None; 256];
        let composition = self.composition.as_ref().ok_or(PgsError::InvalidWindow)?;
        for _ in 0..count {
            let id = r.u8()? as usize;
            let rect = r.rect()?;
            if windows[id].is_some() || !rect.valid_in(composition.width, composition.height) {
                return Err(PgsError::InvalidWindow);
            }
            windows[id] = Some(rect);
        }
        r.finish(PgsError::InvalidWindow)?;
        self.windows = windows;
        self.has_windows = true;
        Ok(())
    }
    fn end(&mut self) -> Result<(), PgsError> {
        if !self.pending_objects.is_empty() {
            return Err(PgsError::IncompleteObject);
        }
        let composition = self
            .composition
            .take()
            .ok_or(PgsError::InvalidComposition)?;
        if composition.objects.is_empty() {
            return Ok(());
        }
        if self.frames.len() >= MAX_CUES {
            return Err(PgsError::FrameLimit);
        }
        let palette_index =
            self.latest_palettes[composition.palette as usize].ok_or(PgsError::MissingPalette)?;
        let mut objects = Vec::with_capacity(composition.objects.len());
        let mut bitmap_bytes = 0usize;
        for plane in composition.objects {
            let index = *self
                .latest_objects
                .get(&plane.id)
                .ok_or(PgsError::MissingObject)?;
            let object = &self.objects[index];
            if object
                .colors_used
                .iter()
                .zip(self.palettes[palette_index].defined)
                .any(|(&used, defined)| used & !defined != 0)
            {
                return Err(PgsError::InvalidPalette);
            }
            bitmap_bytes += object.bitmap_bytes();
            if bitmap_bytes > MAX_BITMAP_BYTES {
                return Err(PgsError::MemoryLimit);
            }
            let window = if self.has_windows {
                self.windows[plane.window as usize].ok_or(PgsError::MissingWindow)?
            } else {
                Rect {
                    x: 0,
                    y: 0,
                    width: composition.width,
                    height: composition.height,
                }
            };
            if !window.valid_in(composition.width, composition.height) {
                return Err(PgsError::InvalidWindow);
            }
            let source = plane.crop.unwrap_or(Rect {
                x: 0,
                y: 0,
                width: object.width,
                height: object.height,
            });
            if !source.valid_in(object.width, object.height) {
                return Err(PgsError::InvalidObject);
            }
            let left = (plane.x as u32).max(window.x as u32);
            let top = (plane.y as u32).max(window.y as u32);
            let right = (plane.x as u32 + source.width as u32).min(window.right());
            let bottom = (plane.y as u32 + source.height as u32).min(window.bottom());
            if left >= right || top >= bottom {
                return Err(PgsError::InvalidComposition);
            }
            let source = Rect {
                x: source.x + (left - plane.x as u32) as u16,
                y: source.y + (top - plane.y as u32) as u16,
                width: (right - left) as u16,
                height: (bottom - top) as u16,
            };
            let destination = Rect {
                x: left as u16,
                y: top as u16,
                width: source.width,
                height: source.height,
            };
            objects.push(FrameObject {
                object_id: object.id,
                object_version: object.version,
                window_id: plane.window,
                forced: plane.forced,
                source,
                destination,
                window,
                object_index: index,
            });
        }
        self.frames.push(Frame {
            start_ms: composition.time,
            end_ms: u64::MAX,
            canvas_width: composition.width,
            canvas_height: composition.height,
            composition_number: composition.number,
            palette_id: composition.palette,
            palette_version: self.palettes[palette_index].version,
            objects,
            palette_index,
        });
        Ok(())
    }
    fn finish(mut self, timeline: Timeline) -> Result<Track, PgsError> {
        if !self.pending_objects.is_empty() {
            return Err(PgsError::IncompleteObject);
        }
        if self.composition.is_some() {
            return Err(PgsError::MissingEnd);
        }
        // Same-millisecond replacement display sets are not visible intervals.
        self.frames.retain(|frame| frame.start_ms < frame.end_ms);
        if self.frames.is_empty() {
            return Err(PgsError::NoFrames);
        }
        let index = IntervalIndex::new(self.frames.iter().map(|f| (f.start_ms, f.end_ms)))?;
        self.memory_check()?;
        let capacity_bytes = metadata_bytes(&self.objects, &self.palettes, &self.frames)
            + (self.objects.capacity() - self.objects.len()) * std::mem::size_of::<Object>()
            + (self.palettes.capacity() - self.palettes.len()) * std::mem::size_of::<Palette>()
            + (self.frames.capacity() - self.frames.len()) * std::mem::size_of::<Frame>();
        if capacity_bytes + index.storage_bytes() > MAX_METADATA_BYTES {
            return Err(PgsError::MemoryLimit);
        }
        Ok(Track {
            source: self.source.into(),
            objects: self.objects,
            palettes: self.palettes,
            frames: self.frames,
            index,
            timeline,
            cache: VecDeque::with_capacity(MAX_CACHED_FRAMES),
            cached_bytes: 0,
        })
    }
}
/// PGS YCrCb uses the conventional full-range BT.601 conversion. Alpha is
/// retained exactly, and premultiplication is performed only while decoding.
fn ycrcb_argb(y: u8, cr: u8, cb: u8, alpha: u8) -> u32 {
    let y = y as f64;
    let cr = cr as f64 - 128.0;
    let cb = cb as f64 - 128.0;
    let channel = |n: f64| n.round().clamp(0.0, 255.0) as u32;
    ((alpha as u32) << 24)
        | (channel(y + 1.402 * cr) << 16)
        | (channel(y - 0.34414 * cb - 0.71414 * cr) << 8)
        | channel(y + 1.772 * cb)
}
struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }
    fn u8(&mut self) -> Result<u8, PgsError> {
        let value = *self
            .data
            .get(self.offset)
            .ok_or(PgsError::TruncatedSegment)?;
        self.offset += 1;
        Ok(value)
    }
    fn u16(&mut self) -> Result<u16, PgsError> {
        Ok(((self.u8()? as u16) << 8) | self.u8()? as u16)
    }
    fn u24(&mut self) -> Result<usize, PgsError> {
        Ok(((self.u8()? as usize) << 16) | self.u16()? as usize)
    }
    fn rect(&mut self) -> Result<Rect, PgsError> {
        Ok(Rect {
            x: self.u16()?,
            y: self.u16()?,
            width: self.u16()?,
            height: self.u16()?,
        })
    }
    fn remaining(&self) -> &'a [u8] {
        &self.data[self.offset..]
    }
    fn finish(self, error: PgsError) -> Result<(), PgsError> {
        if self.offset == self.data.len() {
            Ok(())
        } else {
            Err(error)
        }
    }
}
