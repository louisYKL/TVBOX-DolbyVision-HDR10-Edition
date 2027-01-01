//! A bounded, allocation-conscious subtitle core.
//!
//! The parsers in this crate only depend on the Rust standard library.  Parsed
//! strings live in [`StringArena`] and cues refer to them by [`StringId`], so a
//! caller can put an explicit upper bound on retained subtitle data.

pub mod ass;
pub mod pgs;
pub mod timeline;
pub use ass::{parse_ass_track, parse_ass_track_with_timeline, AssTrack};
pub use timeline::{IntervalIndex, SelectError, TextTrack};

use std::fmt;

/// Maximum input accepted by either text parser.
pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of cues retained in one document.
pub const MAX_CUES: usize = 100_000;
/// Maximum number of strings needed by a parsed document (id, text, settings).
pub const MAX_ARENA_STRINGS: usize = MAX_CUES * 3;

/// Compatibility name for callers that describe this limit as a cue count.
pub const MAX_CUE_COUNT: usize = MAX_CUES;
/// Compatibility name for callers that describe this limit as a document size.
pub const MAX_DOCUMENT_BYTES: usize = MAX_INPUT_BYTES;

/// A millisecond position on the source subtitle timeline.
pub type TimestampMs = u64;
/// A source timeline generation identifier.
pub type Generation = u64;

/// The supported input formats.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubtitleFormat {
    Srt,
    Vtt,
    Ass,
    Pgs,
}

impl SubtitleFormat {
    /// Upper-case aliases are convenient at FFI boundaries while the Rust
    /// variants retain normal Rust naming.
    #[allow(non_upper_case_globals)]
    pub const SRT: Self = Self::Srt;
    #[allow(non_upper_case_globals)]
    pub const VTT: Self = Self::Vtt;
    #[allow(non_upper_case_globals)]
    pub const ASS: Self = Self::Ass;
    #[allow(non_upper_case_globals)]
    pub const PGS: Self = Self::Pgs;
}

/// Short alias used by format-selection APIs.
pub type Format = SubtitleFormat;

/// A stable index into a [`StringArena`].
///
/// An ID is only meaningful with the arena that created it.  It is deliberately
/// a small integer so that a cue stays compact even when a document has many
/// cues.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StringId(u32);

impl StringId {
    /// Construct an ID from its raw index.  This is primarily useful at an FFI
    /// boundary; [`StringArena::get`] still validates that it belongs to the
    /// arena being queried.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the raw index of this ID.
    pub const fn raw(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    start: usize,
    len: usize,
}

/// Errors produced when an arena bound is reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArenaError {
    /// Adding the string would exceed the byte bound.
    ByteLimit,
    /// Adding another string would exceed the entry bound.
    StringLimit,
}

impl fmt::Display for ArenaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ByteLimit => f.write_str("subtitle string arena byte limit exceeded"),
            Self::StringLimit => f.write_str("subtitle string arena string limit exceeded"),
        }
    }
}

impl std::error::Error for ArenaError {}

/// Bounded contiguous storage for all strings in a subtitle document.
///
/// `StringArena` stores each string once per call to [`intern`](Self::intern)
/// and returns a compact ID.  It does not use a hash table, so its memory use is
/// exactly the bytes and index entries requested by the caller.  Both limits
/// are hard limits: an insertion that does not fit leaves the arena unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StringArena {
    bytes: Vec<u8>,
    spans: Vec<Span>,
    max_bytes: usize,
    max_strings: usize,
}

impl StringArena {
    /// Create an arena with `max_bytes` of string data and the standard maximum
    /// number of entries for a parsed subtitle document.
    pub fn new(max_bytes: usize) -> Self {
        Self::with_limits(max_bytes, MAX_ARENA_STRINGS)
    }

    /// Create an arena with explicit byte and entry limits.
    pub fn with_limits(max_bytes: usize, max_strings: usize) -> Self {
        Self {
            bytes: Vec::new(),
            spans: Vec::new(),
            max_bytes,
            max_strings,
        }
    }

    /// Add a UTF-8 string and return its arena ID.
    pub fn intern(&mut self, value: &str) -> Result<StringId, ArenaError> {
        if self.spans.len() >= self.max_strings {
            return Err(ArenaError::StringLimit);
        }
        let new_len = self
            .bytes
            .len()
            .checked_add(value.len())
            .ok_or(ArenaError::ByteLimit)?;
        if new_len > self.max_bytes {
            return Err(ArenaError::ByteLimit);
        }
        let index = u32::try_from(self.spans.len()).map_err(|_| ArenaError::StringLimit)?;
        let start = self.bytes.len();
        self.bytes.extend_from_slice(value.as_bytes());
        self.spans.push(Span {
            start,
            len: value.len(),
        });
        Ok(StringId(index))
    }

    /// Look up an ID.  An ID from another arena, or a fabricated out-of-range
    /// ID, returns `None` rather than indexing outside the arena.
    pub fn get(&self, id: StringId) -> Option<&str> {
        let span = self.spans.get(usize::try_from(id.0).ok()?)?;
        let bytes = self
            .bytes
            .get(span.start..span.start.checked_add(span.len)?)?;
        // Every value enters through `&str`, so this conversion cannot fail.
        std::str::from_utf8(bytes).ok()
    }

    /// Number of strings currently stored.
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Whether the arena has no strings.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Number of string-data bytes currently stored.
    pub fn bytes_used(&self) -> usize {
        self.bytes.len()
    }

    /// Allocated string/index storage (used by bounded scene owners).
    pub fn storage_bytes(&self) -> usize {
        self.bytes.capacity() + self.spans.capacity() * std::mem::size_of::<Span>()
    }

    /// Configured byte bound.
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Configured string-entry bound.
    pub const fn max_strings(&self) -> usize {
        self.max_strings
    }
}

/// Short name for the bounded string arena.
pub type Arena = StringArena;

/// A parsed subtitle cue with all textual fields represented by arena IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cue {
    /// Optional sequence number (SRT) or cue identifier (VTT).
    pub id: Option<StringId>,
    /// Start position on the source timeline, in milliseconds.
    pub start_ms: TimestampMs,
    /// End position on the source timeline, in milliseconds.
    pub end_ms: TimestampMs,
    /// Cue payload ID.
    pub text: StringId,
    /// Raw cue settings, if present after the end timestamp.
    pub settings: Option<StringId>,
}

impl Cue {
    pub const fn start(&self) -> TimestampMs {
        self.start_ms
    }

    pub const fn end(&self) -> TimestampMs {
        self.end_ms
    }
}

/// Explicit alias for users that call the common cue representation a DTO.
pub type CueDto = Cue;

/// A source timeline generation and a signed presentation offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timeline {
    pub generation: Generation,
    pub offset_ms: i64,
}

impl Timeline {
    pub const fn new(generation: Generation, offset_ms: i64) -> Self {
        Self {
            generation,
            offset_ms,
        }
    }

    pub const fn generation(self) -> Generation {
        self.generation
    }

    pub const fn offset_ms(self) -> i64 {
        self.offset_ms
    }

    /// Apply the signed offset without allowing a negative timestamp or an
    /// integer overflow.
    pub fn apply(self, timestamp_ms: TimestampMs) -> Result<TimestampMs, TimelineError> {
        if self.offset_ms >= 0 {
            timestamp_ms
                .checked_add(self.offset_ms as u64)
                .ok_or(TimelineError::Overflow)
        } else {
            timestamp_ms
                .checked_sub(self.offset_ms.unsigned_abs())
                .ok_or(TimelineError::Underflow)
        }
    }

    /// Apply this timeline to both ends of a cue.
    pub fn apply_cue(self, cue: &Cue) -> Result<(TimestampMs, TimestampMs), TimelineError> {
        Ok((self.apply(cue.start_ms)?, self.apply(cue.end_ms)?))
    }
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

/// Errors from applying a signed presentation offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimelineError {
    Underflow,
    Overflow,
}

impl fmt::Display for TimelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Underflow => "subtitle timeline offset underflow",
            Self::Overflow => "subtitle timeline offset overflow",
        })
    }
}

impl std::error::Error for TimelineError {}

/// A parsed subtitle document and the arena that owns its strings.
#[derive(Clone, Debug, PartialEq)]
pub struct Subtitle {
    pub cues: Vec<Cue>,
    pub arena: StringArena,
    pub timeline: Timeline,
}

impl Subtitle {
    /// Resolve a cue payload ID against this document's arena.
    pub fn text(&self, cue: &Cue) -> Option<&str> {
        self.arena.get(cue.text)
    }

    /// Resolve any arena ID against this document's arena.
    pub fn string(&self, id: StringId) -> Option<&str> {
        self.arena.get(id)
    }

    /// Resolve the optional cue identifier.
    pub fn cue_id(&self, cue: &Cue) -> Option<&str> {
        cue.id.and_then(|id| self.arena.get(id))
    }

    /// Resolve the optional raw cue settings.
    pub fn settings(&self, cue: &Cue) -> Option<&str> {
        cue.settings.and_then(|id| self.arena.get(id))
    }

    /// Return the cue's presentation times after applying this document's
    /// generation/offset timeline.
    pub fn effective_times(&self, cue: &Cue) -> Result<(TimestampMs, TimestampMs), TimelineError> {
        self.timeline.apply_cue(cue)
    }

    /// Replace the presentation timeline without reparsing cue text.
    pub fn set_timeline(&mut self, timeline: Timeline) {
        self.timeline = timeline;
    }
}

/// Errors returned by the text parsers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    InputTooLarge,
    InvalidUtf8,
    InvalidHeader,
    InvalidSequence,
    InvalidCue,
    InvalidTimestamp,
    InvalidSettings,
    CueLimitExceeded,
    ArenaFull,
    UnsupportedFormat(SubtitleFormat),
}

impl ParseError {
    /// Aliases kept for callers that use shorter limit names.
    #[allow(non_upper_case_globals)]
    pub const TooLarge: Self = Self::InputTooLarge;
    #[allow(non_upper_case_globals)]
    pub const TooManyCues: Self = Self::CueLimitExceeded;
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InputTooLarge => "subtitle input exceeds the 8 MiB limit",
            Self::InvalidUtf8 => "subtitle input is not valid UTF-8",
            Self::InvalidHeader => "invalid WebVTT header",
            Self::InvalidSequence => "invalid SRT sequence number",
            Self::InvalidCue => "malformed subtitle cue",
            Self::InvalidTimestamp => "invalid subtitle timestamp or time range",
            Self::InvalidSettings => "invalid subtitle cue settings",
            Self::CueLimitExceeded => "subtitle cue limit exceeded",
            Self::ArenaFull => "subtitle string arena limit exceeded",
            Self::UnsupportedFormat(format) => match format {
                SubtitleFormat::Pgs => {
                    "PGS has bitmap data; use pgs::Track instead of the flat Cue parser"
                }
                SubtitleFormat::Ass => "subtitle format is not supported",
                SubtitleFormat::Srt | SubtitleFormat::Vtt => "subtitle format is not supported",
            },
        };
        f.write_str(message)
    }
}

impl std::error::Error for ParseError {}

impl From<ArenaError> for ParseError {
    fn from(_: ArenaError) -> Self {
        Self::ArenaFull
    }
}

struct Builder {
    cues: Vec<Cue>,
    arena: StringArena,
    timeline: Timeline,
}

impl Builder {
    fn new(timeline: Timeline) -> Self {
        Self {
            cues: Vec::with_capacity(MAX_CUES.min(1024)),
            arena: StringArena::with_limits(MAX_INPUT_BYTES, MAX_ARENA_STRINGS),
            timeline,
        }
    }

    fn push(
        &mut self,
        id: Option<&str>,
        start_ms: TimestampMs,
        end_ms: TimestampMs,
        text: &str,
        settings: Option<&str>,
    ) -> Result<(), ParseError> {
        if self.cues.len() >= MAX_CUES {
            return Err(ParseError::CueLimitExceeded);
        }
        let id = id.map(|value| self.arena.intern(value)).transpose()?;
        let text = self.arena.intern(text)?;
        let settings = settings
            .filter(|value| !value.is_empty())
            .map(|value| self.arena.intern(value))
            .transpose()?;
        self.cues.push(Cue {
            id,
            start_ms,
            end_ms,
            text,
            settings,
        });
        Ok(())
    }

    fn finish(self) -> Subtitle {
        Subtitle {
            cues: self.cues,
            arena: self.arena,
            timeline: self.timeline,
        }
    }
}

#[derive(Clone, Copy)]
struct Line<'a> {
    text: &'a str,
    #[allow(dead_code)]
    number: usize,
}

struct Lines<'a> {
    source: &'a str,
    offset: usize,
    number: usize,
}

impl<'a> Lines<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            offset: 0,
            number: 1,
        }
    }
}

impl<'a> Iterator for Lines<'a> {
    type Item = Line<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.source.len() {
            return None;
        }
        let start = self.offset;
        let bytes = self.source.as_bytes();
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'\r' && bytes[end] != b'\n' {
            end += 1;
        }
        let text = &self.source[start..end];
        if end < bytes.len() {
            if bytes[end] == b'\r' {
                end += 1;
                if end < bytes.len() && bytes[end] == b'\n' {
                    end += 1;
                }
            } else {
                end += 1;
            }
        }
        self.offset = end;
        let line = Line {
            text,
            number: self.number,
        };
        self.number += 1;
        Some(line)
    }
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn next_nonempty<'a>(lines: &mut Lines<'a>) -> Option<Line<'a>> {
    lines.find(|line| !is_blank(line.text))
}

fn skip_block(lines: &mut Lines<'_>) {
    for line in lines {
        if is_blank(line.text) {
            break;
        }
    }
}

fn has_arrow(line: &str) -> bool {
    line.match_indices("-->").nth(1).is_some() || line.contains("-->")
}

fn parse_fixed_digits(value: &str, min_len: usize, max_len: usize) -> Option<u64> {
    if value.len() < min_len
        || value.len() > max_len
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    value.bytes().try_fold(0_u64, |number, byte| {
        number
            .checked_mul(10)
            .and_then(|number| number.checked_add(u64::from(byte - b'0')))
    })
}

fn millis(hours: u64, minutes: u64, seconds: u64, milliseconds: u64) -> Option<u64> {
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    hours
        .checked_mul(60 * 60 * 1000)
        .and_then(|value| value.checked_add(minutes * 60 * 1000))
        .and_then(|value| value.checked_add(seconds * 1000))
        .and_then(|value| value.checked_add(milliseconds))
}

fn parse_srt_timestamp(value: &str) -> Option<u64> {
    let mut fields = value.split(':');
    let hours = parse_fixed_digits(fields.next()?, 2, usize::MAX)?;
    let minutes = parse_fixed_digits(fields.next()?, 2, 2)?;
    let seconds_and_millis = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let (seconds, milliseconds) = seconds_and_millis.split_once(',')?;
    if seconds_and_millis.matches(',').count() != 1 {
        return None;
    }
    let seconds = parse_fixed_digits(seconds, 2, 2)?;
    let milliseconds = parse_fixed_digits(milliseconds, 3, 3)?;
    millis(hours, minutes, seconds, milliseconds)
}

fn parse_vtt_timestamp(value: &str) -> Option<u64> {
    let mut fields = value.split(':');
    let first = fields.next()?;
    let second = fields.next()?;
    let third = fields.next();
    if fields.next().is_some() {
        return None;
    }
    let (hours, minutes_text, seconds_and_millis) = match third {
        Some(seconds) => (parse_fixed_digits(first, 2, usize::MAX)?, second, seconds),
        None => (0, first, second),
    };
    let minutes = parse_fixed_digits(minutes_text, 2, 2)?;
    let (seconds, milliseconds) = seconds_and_millis.split_once('.')?;
    if seconds_and_millis.matches('.').count() != 1 {
        return None;
    }
    let seconds = parse_fixed_digits(seconds, 2, 2)?;
    let milliseconds = parse_fixed_digits(milliseconds, 3, 3)?;
    millis(hours, minutes, seconds, milliseconds)
}

fn split_timestamp_and_settings(value: &str) -> (&str, &str) {
    for (index, character) in value.char_indices() {
        if character.is_whitespace() {
            return (&value[..index], value[index..].trim());
        }
    }
    (value, "")
}

fn validate_settings(value: &str) -> Result<Option<&str>, ParseError> {
    if value.is_empty() {
        return Ok(None);
    }
    for setting in value.split_whitespace() {
        let Some((name, setting_value)) = setting.split_once(':') else {
            return Err(ParseError::InvalidSettings);
        };
        if name.is_empty()
            || setting_value.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(ParseError::InvalidSettings);
        }
    }
    Ok(Some(value))
}

fn parse_timing_line(
    line: &str,
    format: SubtitleFormat,
) -> Result<(TimestampMs, TimestampMs, Option<&str>), ParseError> {
    let mut arrows = line.match_indices("-->");
    let Some((arrow, _)) = arrows.next() else {
        return Err(ParseError::InvalidCue);
    };
    if arrows.next().is_some() {
        return Err(ParseError::InvalidCue);
    }
    let left_part = &line[..arrow];
    let right_part = &line[arrow + 3..];
    if !left_part.chars().last().is_some_and(char::is_whitespace)
        || !right_part.chars().next().is_some_and(char::is_whitespace)
    {
        return Err(ParseError::InvalidCue);
    }
    let start_text = left_part.trim();
    let right_text = right_part.trim();
    let (end_text, settings_text) = split_timestamp_and_settings(right_text);
    let parse_timestamp = match format {
        SubtitleFormat::Srt => parse_srt_timestamp,
        SubtitleFormat::Vtt => parse_vtt_timestamp,
        SubtitleFormat::Ass | SubtitleFormat::Pgs => return Err(ParseError::InvalidCue),
    };
    let start = parse_timestamp(start_text).ok_or(ParseError::InvalidTimestamp)?;
    let end = parse_timestamp(end_text).ok_or(ParseError::InvalidTimestamp)?;
    if start >= end {
        return Err(ParseError::InvalidTimestamp);
    }
    let settings = validate_settings(settings_text)?;
    Ok((start, end, settings))
}

fn read_payload(lines: &mut Lines<'_>) -> String {
    let mut payload = String::new();
    let mut has_line = false;
    for line in lines {
        if is_blank(line.text) {
            break;
        }
        if has_line {
            payload.push('\n');
        }
        payload.push_str(line.text);
        has_line = true;
    }
    payload
}

fn decode_utf8(input: &[u8]) -> Result<&str, ParseError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(ParseError::InputTooLarge);
    }
    let input = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input);
    std::str::from_utf8(input).map_err(|_| ParseError::InvalidUtf8)
}

/// Parse an SRT document using the zero generation and zero offset timeline.
pub fn parse_srt(input: &[u8]) -> Result<Subtitle, ParseError> {
    parse_srt_with_timeline(input, Timeline::default())
}

/// Parse an SRT document with an explicit presentation timeline.
pub fn parse_srt_with_timeline(input: &[u8], timeline: Timeline) -> Result<Subtitle, ParseError> {
    let source = decode_utf8(input)?;
    let mut lines = Lines::new(source);
    let mut builder = Builder::new(timeline);

    while let Some(first) = next_nonempty(&mut lines) {
        let first_text = first.text.trim();
        let (id, timing_line) = if has_arrow(first_text) {
            (None, first_text)
        } else {
            if first_text.is_empty() || !first_text.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(ParseError::InvalidSequence);
            }
            let timing = lines.next().ok_or(ParseError::InvalidCue)?;
            if is_blank(timing.text) {
                return Err(ParseError::InvalidCue);
            }
            (Some(first_text), timing.text.trim())
        };
        let (start, end, settings) = parse_timing_line(timing_line, SubtitleFormat::Srt)?;
        let payload = read_payload(&mut lines);
        builder.push(id, start, end, &payload, settings)?;
    }

    Ok(builder.finish())
}

fn is_vtt_block_start(line: &str, keyword: &str) -> bool {
    let line = line.trim();
    line == keyword
        || line
            .as_bytes()
            .get(keyword.len())
            .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
            && line.starts_with(keyword)
}

/// Parse a WebVTT document using the zero generation and zero offset timeline.
pub fn parse_vtt(input: &[u8]) -> Result<Subtitle, ParseError> {
    parse_vtt_with_timeline(input, Timeline::default())
}

/// Parse a WebVTT document with an explicit presentation timeline.
pub fn parse_vtt_with_timeline(input: &[u8], timeline: Timeline) -> Result<Subtitle, ParseError> {
    let source = decode_utf8(input)?;
    let mut lines = Lines::new(source);
    let header = lines.next().ok_or(ParseError::InvalidHeader)?;
    let header = header.text;
    if !(header == "WEBVTT"
        || (header.starts_with("WEBVTT")
            && header
                .as_bytes()
                .get(6)
                .is_some_and(|byte| *byte == b' ' || *byte == b'\t')))
    {
        return Err(ParseError::InvalidHeader);
    }

    let mut builder = Builder::new(timeline);
    while let Some(first) = next_nonempty(&mut lines) {
        let trimmed = first.text.trim();
        if is_vtt_block_start(trimmed, "NOTE")
            || is_vtt_block_start(trimmed, "STYLE")
            || is_vtt_block_start(trimmed, "REGION")
        {
            skip_block(&mut lines);
            continue;
        }

        let (id, timing_line) = if has_arrow(trimmed) {
            (None, trimmed)
        } else {
            if trimmed.is_empty() {
                return Err(ParseError::InvalidCue);
            }
            let timing = lines.next().ok_or(ParseError::InvalidCue)?;
            if is_blank(timing.text) {
                return Err(ParseError::InvalidCue);
            }
            (Some(trimmed), timing.text.trim())
        };
        let (start, end, settings) = parse_timing_line(timing_line, SubtitleFormat::Vtt)?;
        let payload = read_payload(&mut lines);
        builder.push(id, start, end, &payload, settings)?;
    }

    Ok(builder.finish())
}

fn parse_ass_timestamp(value: &str) -> Option<u64> {
    let mut fields = value.trim().split(':');
    let hours = parse_fixed_digits(fields.next()?, 1, usize::MAX)?;
    let minutes = parse_fixed_digits(fields.next()?, 1, 2)?;
    let seconds_and_fraction = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let (seconds, fraction) = seconds_and_fraction.split_once('.')?;
    let seconds = parse_fixed_digits(seconds, 1, 2)?;
    if fraction.is_empty()
        || fraction.len() > 3
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let fraction_len = fraction.len();
    let fraction = parse_fixed_digits(fraction, fraction_len, fraction_len)?;
    let milliseconds = match fraction_len {
        1 => fraction * 100,
        2 => fraction * 10,
        _ => fraction,
    };
    millis(hours, minutes, seconds, milliseconds)
}

/// Legacy plain-text ASS adapter. Use [`parse_ass_track`] to retain styled runs.
/// Parse with the zero generation and zero offset timeline.
pub fn parse_ass(input: &[u8]) -> Result<Subtitle, ParseError> {
    parse_ass_with_timeline(input, Timeline::default())
}

/// Legacy flat-cue adapter with an explicit presentation timeline.
/// Native overlays should load [`AssTrack`] instead: this compatibility API's
/// historical Cue layout has no place to represent styles.
pub fn parse_ass_with_timeline(input: &[u8], timeline: Timeline) -> Result<Subtitle, ParseError> {
    let track =
        ass::parse_ass_track_with_timeline(input, timeline).map_err(|error| match error {
            ass::AssError::InputTooLarge => ParseError::InputTooLarge,
            ass::AssError::InvalidUtf8 => ParseError::InvalidUtf8,
            ass::AssError::InvalidHeader | ass::AssError::InvalidFormat => {
                ParseError::InvalidHeader
            }
            ass::AssError::InvalidTimestamp => ParseError::InvalidTimestamp,
            ass::AssError::CueLimit => ParseError::CueLimitExceeded,
            ass::AssError::MemoryLimit | ass::AssError::RunLimit | ass::AssError::StyleLimit => {
                ParseError::ArenaFull
            }
            _ => ParseError::InvalidCue,
        })?;
    let mut builder = Builder::new(timeline);
    for cue in track.cues() {
        builder.push(
            None,
            cue.start_ms,
            cue.end_ms,
            track.arena().get(cue.text).ok_or(ParseError::InvalidCue)?,
            None,
        )?;
    }
    Ok(builder.finish())
}

/// Parse one of the implemented text formats.
pub fn parse(input: &[u8], format: SubtitleFormat) -> Result<Subtitle, ParseError> {
    match format {
        SubtitleFormat::Srt => parse_srt(input),
        SubtitleFormat::Vtt => parse_vtt(input),
        SubtitleFormat::Ass => parse_ass(input),
        SubtitleFormat::Pgs => Err(ParseError::UnsupportedFormat(format)),
    }
}

/// Error boundary for an externally supplied decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    Parse(ParseError),
}

impl From<ParseError> for DecodeError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

/// Extension point for legacy text-only decoders. The native styled ASS and
/// bitmap PGS track APIs intentionally use separate DTOs rather than losing
/// styling or pixels to fit the historical [`Cue`] fields.
pub trait SubtitleDecoder {
    fn decode(&self, input: &[u8]) -> Result<Subtitle, DecodeError>;
}

/// Legacy text-only ASS decoder extension. Native styled parsing is available
/// through [`AssTrack`] and does not use this flattening trait.
pub trait AssDecoder: SubtitleDecoder {}

/// Legacy decoder extension. Native PGS bitmap parsing is available through
/// [`pgs::Track`], whose pixels cannot be represented by the text-only Cue DTO.
pub trait PgsDecoder: SubtitleDecoder {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_is_bounded_and_ids_are_stable() {
        let mut arena = StringArena::with_limits(3, 2);
        let first = arena.intern("ab").unwrap();
        assert_eq!(arena.get(first), Some("ab"));
        assert_eq!(arena.intern("cd"), Err(ArenaError::ByteLimit));
        assert_eq!(arena.intern("x"), Ok(StringId::from_raw(1)));
        assert_eq!(arena.intern(""), Err(ArenaError::StringLimit));
        assert_eq!(arena.get(StringId::from_raw(99)), None);
    }

    #[test]
    fn timeline_applies_generation_and_signed_offset() {
        let timeline = Timeline::new(7, -250);
        assert_eq!(timeline.generation(), 7);
        assert_eq!(timeline.offset_ms(), -250);
        assert_eq!(timeline.apply(500), Ok(250));
        assert_eq!(timeline.apply(100), Err(TimelineError::Underflow));
    }

    #[test]
    fn srt_accepts_bom_crlf_sequence_and_settings() {
        let source = b"\xef\xbb\xbf1\r\n00:00:01,000 --> 00:00:03,500\r\nHello\r\nworld\r\n\r\n";
        let subtitle = parse_srt(source).unwrap();
        assert_eq!(subtitle.cues.len(), 1);
        let cue = subtitle.cues[0];
        assert_eq!(subtitle.cue_id(&cue), Some("1"));
        assert_eq!(subtitle.text(&cue), Some("Hello\nworld"));
        assert_eq!((cue.start_ms, cue.end_ms), (1_000, 3_500));
    }

    #[test]
    fn vtt_skips_note_style_region_and_keeps_settings() {
        let source = b"\xef\xbb\xbfWEBVTT - example\r\n\r\nNOTE this is ignored\r\ncontains --> safely\r\n\r\nSTYLE\r\n::cue { color: lime }\r\n\r\nREGION\r\nRegion: id\r\n\r\ncue-id\r\n00:01.000 --> 00:03.250 align:start position:20%\r\nA <b>cue</b>\r\n";
        let subtitle = parse_vtt(source).unwrap();
        assert_eq!(subtitle.cues.len(), 1);
        let cue = subtitle.cues[0];
        assert_eq!(subtitle.cue_id(&cue), Some("cue-id"));
        assert_eq!(subtitle.text(&cue), Some("A <b>cue</b>"));
        assert_eq!(subtitle.settings(&cue), Some("align:start position:20%"));
        assert_eq!((cue.start_ms, cue.end_ms), (1_000, 3_250));
    }

    #[test]
    fn invalid_time_ranges_and_headers_are_rejected() {
        assert_eq!(
            parse_srt(b"1\n00:00:02,000 --> 00:00:02,000\nnope"),
            Err(ParseError::InvalidTimestamp)
        );
        assert_eq!(
            parse_vtt(b"WEBVTT\n\n00:60.000 --> 01:00.000\nnope"),
            Err(ParseError::InvalidTimestamp)
        );
        assert_eq!(parse_vtt(b"WEBVTTX\n"), Err(ParseError::InvalidHeader));
        assert_eq!(parse_srt(&[0xff]), Err(ParseError::InvalidUtf8));
    }

    #[test]
    fn input_and_cue_limits_are_enforced() {
        assert_eq!(
            parse_srt(&vec![b'a'; MAX_INPUT_BYTES + 1]),
            Err(ParseError::InputTooLarge)
        );

        let mut source = String::new();
        for index in 0..=MAX_CUES {
            source.push_str(&format!("{index}\n00:00:00,001 --> 00:00:00,002\nx\n\n"));
        }
        assert_eq!(
            parse_srt(source.as_bytes()),
            Err(ParseError::CueLimitExceeded)
        );
    }
}
