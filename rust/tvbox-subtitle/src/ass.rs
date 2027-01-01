//! Native ASS/SSA text scenes, without a libass dependency or glyph rasterizer.
//! Styles and static overrides remain structured data, not flattened HTML.
use crate::timeline::{presentation_times, IntervalIndex, SelectError};
use crate::{
    decode_utf8, parse_ass_timestamp, Generation, StringArena, StringId, Timeline, MAX_CUES,
    MAX_INPUT_BYTES,
};
use std::{collections::BTreeMap, fmt, ops::Range};

pub const MAX_STYLES: usize = 2048;
pub const MAX_RUNS: usize = 131_072;
pub const MAX_TRACK_BYTES: usize = 48 * 1024 * 1024;
const MAX_FIELDS: usize = 64;

// TTML and broadcast formats feed structured cues into the same indexed render
// owner. They do not serialize text into ASS overrides or reparse per frame.
#[path = "styled.rs"]
pub mod styled;

/// Straight (not premultiplied) RGBA, with opacity rather than ASS transparency.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}
impl Rgba {
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    pub const fn rgba_u32(self) -> u32 {
        ((self.r as u32) << 24) | ((self.g as u32) << 16) | ((self.b as u32) << 8) | self.a as u32
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub font: Option<StringId>,
    pub font_size: Option<f32>,
    pub primary: Rgba,
    pub secondary: Rgba,
    pub outline: Rgba,
    pub background: Rgba,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub scale_x: f32,
    pub scale_y: f32,
    pub spacing: f32,
    pub rotation_z: f32,
    pub border_x: f32,
    pub border_y: f32,
    pub shadow_x: f32,
    pub shadow_y: f32,
    /// ASS 1 = outline/shadow, 3 = opaque box.
    pub border_style: u8,
}
impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: None,
            font_size: None,
            primary: Rgba::WHITE,
            secondary: Rgba {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            outline: Rgba::BLACK,
            background: Rgba::BLACK,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            scale_x: 100.0,
            scale_y: 100.0,
            spacing: 0.0,
            rotation_z: 0.0,
            border_x: 0.0,
            border_y: 0.0,
            shadow_x: 0.0,
            shadow_y: 0.0,
            border_style: 1,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Margins {
    pub left: u32,
    pub right: u32,
    pub vertical: u32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Numeric ASS keypad alignment, 1..=9. SSA values are translated.
    pub alignment: u8,
    pub margins: Margins,
    pub position: Option<Point>,
    pub origin: Option<Point>,
    pub wrap_style: u8,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            alignment: 2,
            margins: Margins::default(),
            position: None,
            origin: None,
            wrap_style: 0,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub name: StringId,
    pub text: TextStyle,
    pub layout: Layout,
}

/// Time and geometry effects parsed from an ASS dialogue.  The renderer may
/// evaluate these values against the subtitle clock without reparsing text.
/// Keeping them on the cue also preserves the original override semantics for
/// callers that provide a frame aware painter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AssEffects {
    pub fade_in_ms: u32,
    pub fade_out_ms: u32,
    pub fade: Option<[u32; 7]>,
    pub karaoke: Vec<(u8, u32)>,
    pub clip: Option<ClipRect>,
    pub inverse_clip: bool,
    pub motion: Option<Motion>,
    pub blur: f32,
    pub rotation_x: f32,
    pub rotation_y: f32,
    pub transform: Option<AssTransform>,
    pub vector: Option<VectorPath>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipRect {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub from: Point,
    pub to: Point,
    pub start_ms: Option<u32>,
    pub end_ms: Option<u32>,
}

/// A bounded ASS transform. Common style properties are interpolated by the
/// frame-aware painter without reparsing the dialogue on every frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AssTransform {
    pub start_ms: u32,
    pub end_ms: u32,
    pub acceleration: f32,
    pub from: TextStyle,
    pub to: TextStyle,
}

/// ASS vector drawing flattened to bounded polygons during parsing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VectorPath {
    pub polygons: Vec<Vec<Point>>,
    pub style: TextStyle,
}

/// These features were not rendered by the legacy C++/TextView ASS engine.
/// Their presence is reported per cue and per track; the fallback is explicit.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsupportedFeature {
    VectorDrawing,
    Transform,
    Motion,
    Karaoke,
    Fade,
    Clip,
    Rotation3d,
    Blur,
    LegacyEffect,
    EmbeddedFonts,
    EmbeddedGraphics,
    UnknownOverride,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UnsupportedFeatures(u32);
impl UnsupportedFeatures {
    pub fn contains(self, feature: UnsupportedFeature) -> bool {
        self.0 & (1 << feature as u8) != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn bits(self) -> u32 {
        self.0
    }
    fn insert(&mut self, feature: UnsupportedFeature) {
        self.0 |= 1 << feature as u8;
    }
    fn extend(&mut self, other: Self) {
        self.0 |= other.0;
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub play_res_x: Option<u32>,
    pub play_res_y: Option<u32>,
    pub timer_percent: f64,
    pub wrap_style: u8,
    pub scaled_border_and_shadow: bool,
    pub reverse_collisions: bool,
}
impl Default for Header {
    fn default() -> Self {
        Self {
            play_res_x: None,
            play_res_y: None,
            timer_percent: 100.0,
            wrap_style: 0,
            scaled_border_and_shadow: false,
            reverse_collisions: false,
        }
    }
}
/// Runs index a cue's normalized UTF-8 payload. UTF-16 offsets are also supplied
/// for Android spans; neither offset is a source-file offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyledRun {
    pub start_byte: u32,
    pub end_byte: u32,
    pub start_utf16: u32,
    pub end_utf16: u32,
    pub style: TextStyle,
}
#[derive(Clone, Debug, PartialEq)]
pub struct AssCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub layer: i32,
    pub order: u32,
    pub text: StringId,
    pub style_index: Option<u32>,
    pub layout: Layout,
    pub runs: Range<u32>,
    pub unsupported: UnsupportedFeatures,
    pub effects: AssEffects,
}
#[derive(Clone, Copy, Debug)]
pub struct StyledCueDto<'a> {
    pub generation: Generation,
    pub start_ms: u64,
    pub end_ms: u64,
    pub cue: &'a AssCue,
    pub text: &'a str,
    pub runs: &'a [StyledRun],
    pub arena: &'a StringArena,
}
impl StyledCueDto<'_> {
    pub fn run_text(&self, run: &StyledRun) -> Option<&str> {
        self.text
            .get(run.start_byte as usize..run.end_byte as usize)
    }
    pub fn font(&self, run: &StyledRun) -> Option<&str> {
        run.style.font.and_then(|id| self.arena.get(id))
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssError {
    InputTooLarge,
    InvalidUtf8,
    InvalidHeader,
    InvalidFormat,
    InvalidStyle,
    InvalidCue,
    InvalidTimestamp,
    InvalidOverride,
    CueLimit,
    StyleLimit,
    RunLimit,
    MemoryLimit,
    NoReadableCues,
}
impl fmt::Display for AssError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InputTooLarge => "ASS input exceeds 8 MiB",
            Self::InvalidUtf8 => "ASS input is not UTF-8",
            Self::InvalidHeader => "invalid ASS/SSA header",
            Self::InvalidFormat => "invalid ASS field format",
            Self::InvalidStyle => "malformed ASS style",
            Self::InvalidCue => "malformed ASS dialogue",
            Self::InvalidTimestamp => "invalid ASS time range or Timer scaling",
            Self::InvalidOverride => "malformed ASS override",
            Self::CueLimit => "ASS cue count limit exceeded",
            Self::StyleLimit => "ASS style count limit exceeded",
            Self::RunLimit => "ASS run count limit exceeded",
            Self::MemoryLimit => "ASS retained memory limit exceeded",
            Self::NoReadableCues => "ASS contains no readable text cues",
        })
    }
}
impl std::error::Error for AssError {}

#[derive(Debug)]
pub struct AssTrack {
    header: Header,
    styles: Vec<Style>,
    cues: Vec<AssCue>,
    runs: Vec<StyledRun>,
    arena: StringArena,
    timeline: Timeline,
    index: IntervalIndex,
    unsupported: UnsupportedFeatures,
}
impl AssTrack {
    pub fn load(input: &[u8], timeline: Timeline) -> Result<Self, AssError> {
        parse_ass_track_with_timeline(input, timeline)
    }
    pub fn header(&self) -> &Header {
        &self.header
    }
    pub fn styles(&self) -> &[Style] {
        &self.styles
    }
    pub fn cues(&self) -> &[AssCue] {
        &self.cues
    }
    pub fn arena(&self) -> &StringArena {
        &self.arena
    }
    pub fn unsupported(&self) -> UnsupportedFeatures {
        self.unsupported
    }
    pub fn len(&self) -> usize {
        self.cues.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }
    pub fn timeline(&self) -> Timeline {
        self.timeline
    }
    pub fn set_timeline(&mut self, timeline: Timeline) {
        self.timeline = timeline;
    }
    pub fn select_into(
        &self,
        position: u64,
        generation: Generation,
        out: &mut Vec<usize>,
    ) -> Result<(), SelectError> {
        self.index
            .select_into(position, self.timeline, generation, out)?;
        // ASS layer, then source read order, determines painting order.
        out.sort_unstable_by_key(|&i| (self.cues[i].layer, self.cues[i].order));
        Ok(())
    }
    pub fn render(
        &self,
        index: usize,
        generation: Generation,
    ) -> Result<Option<StyledCueDto<'_>>, SelectError> {
        if generation != self.timeline.generation {
            return Err(SelectError::StaleGeneration);
        }
        let Some(cue) = self.cues.get(index) else {
            return Ok(None);
        };
        let (start_ms, end_ms) = presentation_times(cue.start_ms, cue.end_ms, self.timeline);
        Ok(Some(StyledCueDto {
            generation,
            start_ms,
            end_ms,
            cue,
            text: self
                .arena
                .get(cue.text)
                .ok_or(SelectError::InvalidInterval)?,
            runs: &self.runs[cue.runs.start as usize..cue.runs.end as usize],
            arena: &self.arena,
        }))
    }
    pub fn storage_bytes(&self) -> usize {
        self.arena.storage_bytes()
            + self.styles.capacity() * std::mem::size_of::<Style>()
            + self.cues.capacity() * std::mem::size_of::<AssCue>()
            + self.runs.capacity() * std::mem::size_of::<StyledRun>()
            + self
                .cues
                .iter()
                .filter_map(|cue| cue.effects.vector.as_ref())
                .map(|path| {
                    path.polygons.capacity() * std::mem::size_of::<Vec<Point>>()
                        + path
                            .polygons
                            .iter()
                            .map(|polygon| polygon.capacity() * std::mem::size_of::<Point>())
                            .sum::<usize>()
                })
                .sum::<usize>()
            + self.index.storage_bytes()
    }
}

#[derive(Clone, Copy)]
struct Timer {
    numerator: u64,
    denominator: u64,
}
impl Timer {
    fn parse(text: &str) -> Result<Self, AssError> {
        let normalized = text.trim().replace(',', ".");
        let normalized = normalized.strip_prefix('+').unwrap_or(&normalized);
        let (mantissa, exponent) = match normalized.find(['e', 'E']) {
            Some(i) => (
                &normalized[..i],
                normalized[i + 1..]
                    .parse::<i32>()
                    .map_err(|_| AssError::InvalidHeader)?,
            ),
            None => (normalized, 0),
        };
        if !(-18..=18).contains(&exponent) {
            return Err(AssError::InvalidHeader);
        }
        let mut numerator = 0u64;
        let mut fractional = 0u32;
        let mut dot = false;
        let mut digits = 0;
        for b in mantissa.bytes() {
            if b == b'.' && !dot {
                dot = true;
                continue;
            }
            if !b.is_ascii_digit() {
                return Err(AssError::InvalidHeader);
            }
            numerator = numerator
                .checked_mul(10)
                .and_then(|n| n.checked_add((b - b'0') as u64))
                .ok_or(AssError::InvalidHeader)?;
            if dot {
                fractional += 1;
            }
            digits += 1;
        }
        if digits == 0 || numerator == 0 {
            return Err(AssError::InvalidHeader);
        }
        let power = fractional as i32 - exponent;
        let denominator = if power >= 0 {
            10u64
                .checked_pow(power as u32)
                .ok_or(AssError::InvalidHeader)?
        } else {
            numerator = numerator
                .checked_mul(
                    10u64
                        .checked_pow((-power) as u32)
                        .ok_or(AssError::InvalidHeader)?,
                )
                .ok_or(AssError::InvalidHeader)?;
            1
        };
        Ok(Self {
            numerator,
            denominator,
        })
    }
    fn scale(self, time: u64) -> Result<u64, AssError> {
        let time = u128::from(time)
            .checked_mul(100)
            .and_then(|n| n.checked_mul(u128::from(self.denominator)))
            .ok_or(AssError::InvalidTimestamp)?
            / u128::from(self.numerator);
        u64::try_from(time).map_err(|_| AssError::InvalidTimestamp)
    }
}
#[derive(Clone, Copy, Eq, PartialEq)]
enum Section {
    Other,
    Info,
    AssStyles,
    SsaStyles,
    Events,
    Fonts,
    Graphics,
}
fn section(line: &str) -> Option<Section> {
    let name = line.strip_prefix('[')?.strip_suffix(']')?.trim();
    Some(if name.eq_ignore_ascii_case("script info") {
        Section::Info
    } else if name.eq_ignore_ascii_case("v4+ styles") || name.eq_ignore_ascii_case("v4 styles+") {
        Section::AssStyles
    } else if name.eq_ignore_ascii_case("v4 styles") {
        Section::SsaStyles
    } else if name.eq_ignore_ascii_case("events") {
        Section::Events
    } else if name.eq_ignore_ascii_case("fonts") {
        Section::Fonts
    } else if name.eq_ignore_ascii_case("graphics") {
        Section::Graphics
    } else {
        Section::Other
    })
}
fn format_fields(text: &str, event: bool) -> Result<Vec<String>, AssError> {
    let mut names = Vec::new();
    for value in text.split(',') {
        if names.len() >= MAX_FIELDS || value.trim().is_empty() {
            return Err(AssError::InvalidFormat);
        }
        let name = value.trim().to_ascii_lowercase();
        if names.contains(&name) {
            return Err(AssError::InvalidFormat);
        }
        names.push(name);
    }
    let required: &[&str] = if event {
        &["start", "end", "text"]
    } else {
        &["name"]
    };
    if required
        .iter()
        .any(|field| !names.iter().any(|name| name == field))
        || (event && names.last().map(String::as_str) != Some("text"))
    {
        return Err(AssError::InvalidFormat);
    }
    Ok(names)
}
fn default_style_fields(ssa: bool) -> Vec<String> {
    let fields = if ssa {
        "Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,TertiaryColour,BackColour,Bold,Italic,BorderStyle,Outline,Shadow,Alignment,MarginL,MarginR,MarginV,AlphaLevel,Encoding"
    } else {
        "Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,OutlineColour,BackColour,Bold,Italic,Underline,StrikeOut,ScaleX,ScaleY,Spacing,Angle,BorderStyle,Outline,Shadow,Alignment,MarginL,MarginR,MarginV,Encoding"
    };
    fields.split(',').map(str::to_ascii_lowercase).collect()
}
fn default_event_fields() -> Vec<String> {
    "Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text"
        .split(',')
        .map(str::to_ascii_lowercase)
        .collect()
}
fn number(text: &str) -> Result<f32, AssError> {
    let value = text
        .trim()
        .parse::<f32>()
        .map_err(|_| AssError::InvalidStyle)?;
    if !value.is_finite() || value.abs() > 1_000_000.0 {
        return Err(AssError::InvalidStyle);
    }
    Ok(value)
}
fn positive(text: &str, allow_zero: bool) -> Result<f32, AssError> {
    let value = number(text)?;
    if value < 0.0 || (!allow_zero && value == 0.0) {
        return Err(AssError::InvalidStyle);
    }
    Ok(value)
}
fn uint(text: &str) -> Result<u32, AssError> {
    let n = text
        .trim()
        .parse::<u32>()
        .map_err(|_| AssError::InvalidStyle)?;
    if n > 1_000_000 {
        return Err(AssError::InvalidStyle);
    }
    Ok(n)
}
fn boolean(text: &str) -> Result<bool, AssError> {
    if text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("yes") {
        return Ok(true);
    }
    if text.eq_ignore_ascii_case("false") || text.eq_ignore_ascii_case("no") {
        return Ok(false);
    }
    Ok(number(text)? != 0.0)
}
fn alignment(text: &str, ssa: bool) -> Result<u8, AssError> {
    let value = uint(text)?;
    if ssa {
        // Match ass_track.h's implemented SSA-to-ASS mapping, including its
        // historical bottom/middle convention, rather than silently moving
        // subtitles when replacing the native legacy track.
        const LEGACY_SSA: [u8; 12] = [2, 4, 5, 6, 2, 7, 8, 9, 2, 1, 2, 3];
        LEGACY_SSA
            .get(value as usize)
            .copied()
            .ok_or(AssError::InvalidStyle)
    } else if (1..=9).contains(&value) {
        Ok(value as u8)
    } else {
        Err(AssError::InvalidStyle)
    }
}
fn raw_color(text: &str) -> Result<u32, AssError> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("&H").or_else(|| text.strip_prefix("&h")) {
        let hex = hex.strip_suffix('&').unwrap_or(hex);
        if hex.is_empty() || hex.len() > 8 {
            return Err(AssError::InvalidStyle);
        }
        u32::from_str_radix(hex, 16).map_err(|_| AssError::InvalidStyle)
    } else {
        let value = text.parse::<i64>().map_err(|_| AssError::InvalidStyle)?;
        if value < i32::MIN as i64 || value > u32::MAX as i64 {
            return Err(AssError::InvalidStyle);
        }
        Ok(value as u32)
    }
}
fn color(text: &str, ssa: bool) -> Result<Rgba, AssError> {
    let n = raw_color(text)?;
    Ok(Rgba {
        r: n as u8,
        g: (n >> 8) as u8,
        b: (n >> 16) as u8,
        a: if ssa { 255 } else { 255 - (n >> 24) as u8 },
    })
}
fn intern(arena: &mut StringArena, value: &str) -> Result<StringId, AssError> {
    arena.intern(value).map_err(|_| AssError::MemoryLimit)
}
fn parse_style(
    body: &str,
    fields: &[String],
    ssa: bool,
    arena: &mut StringArena,
    wrap: u8,
) -> Result<Style, AssError> {
    let values: Vec<_> = body.splitn(fields.len() + 1, ',').map(str::trim).collect();
    if values.len() != fields.len() {
        return Err(AssError::InvalidStyle);
    }
    let mut style = Style {
        name: intern(arena, "")?,
        text: TextStyle::default(),
        layout: Layout {
            wrap_style: wrap,
            ..Layout::default()
        },
    };
    let mut alpha = None;
    for (key, value) in fields.iter().zip(values) {
        if value.is_empty() && key != "name" {
            continue;
        }
        match key.as_str() {
            "name" => {
                if value.is_empty() {
                    return Err(AssError::InvalidStyle);
                }
                style.name = intern(arena, value)?;
            }
            "fontname" => style.text.font = Some(intern(arena, value)?),
            "fontsize" => style.text.font_size = Some(positive(value, false)?),
            "primarycolour" | "primarycolor" => style.text.primary = color(value, ssa)?,
            "secondarycolour" | "secondarycolor" => style.text.secondary = color(value, ssa)?,
            "outlinecolour" | "outlinecolor" | "tertiarycolour" => {
                style.text.outline = color(value, ssa)?
            }
            "backcolour" | "backcolor" => style.text.background = color(value, ssa)?,
            "bold" => style.text.bold = boolean(value)?,
            "italic" => style.text.italic = boolean(value)?,
            "underline" => style.text.underline = boolean(value)?,
            "strikeout" => style.text.strikeout = boolean(value)?,
            "alignment" => style.layout.alignment = alignment(value, ssa)?,
            "marginl" => style.layout.margins.left = uint(value)?,
            "marginr" => style.layout.margins.right = uint(value)?,
            "marginv" => style.layout.margins.vertical = uint(value)?,
            "scalex" => style.text.scale_x = positive(value, true)?,
            "scaley" => style.text.scale_y = positive(value, true)?,
            "spacing" => style.text.spacing = number(value)?,
            "angle" => style.text.rotation_z = number(value)?,
            "outline" => {
                let n = positive(value, true)?;
                style.text.border_x = n;
                style.text.border_y = n;
            }
            "shadow" => {
                let n = positive(value, true)?;
                style.text.shadow_x = n;
                style.text.shadow_y = n;
            }
            "borderstyle" => {
                let n = uint(value)?;
                if n != 1 && n != 3 {
                    return Err(AssError::InvalidStyle);
                }
                style.text.border_style = n as u8;
            }
            "alphalevel" if ssa => {
                let n = uint(value)?;
                if n > 255 {
                    return Err(AssError::InvalidStyle);
                }
                alpha = Some(255 - n as u8);
            }
            _ => {}
        }
    }
    if let Some(a) = alpha {
        style.text.primary.a = a;
        style.text.secondary.a = a;
        style.text.outline.a = a;
        style.text.background.a = a;
    }
    Ok(style)
}

pub fn parse_ass_track(input: &[u8]) -> Result<AssTrack, AssError> {
    parse_ass_track_with_timeline(input, Timeline::default())
}
pub fn parse_ass_track_with_timeline(
    input: &[u8],
    timeline: Timeline,
) -> Result<AssTrack, AssError> {
    let source = decode_utf8(input).map_err(|e| match e {
        crate::ParseError::InputTooLarge => AssError::InputTooLarge,
        _ => AssError::InvalidUtf8,
    })?;
    let mut header = Header::default();
    let mut timer = Timer {
        numerator: 100,
        denominator: 1,
    };
    let mut unsupported = UnsupportedFeatures::default();
    let mut sec = Section::Other;
    let mut saw_events = false;
    // Header first, so Timer and PlayRes are not dependent on section order.
    for line in crate::Lines::new(source) {
        let line = line.text.trim();
        if let Some(s) = section(line) {
            sec = s;
            saw_events |= s == Section::Events;
            if s == Section::Fonts {
                unsupported.insert(UnsupportedFeature::EmbeddedFonts);
            }
            if s == Section::Graphics {
                unsupported.insert(UnsupportedFeature::EmbeddedGraphics);
            }
            continue;
        }
        if sec != Section::Info || line.starts_with(';') {
            continue;
        }
        let Some((key, body)) = line.split_once(':') else {
            continue;
        };
        let body = body.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "timer" => {
                timer = Timer::parse(body)?;
                header.timer_percent = timer.numerator as f64 / timer.denominator as f64;
            }
            "playresx" => {
                let n = uint(body).map_err(|_| AssError::InvalidHeader)?;
                if n == 0 {
                    return Err(AssError::InvalidHeader);
                }
                header.play_res_x = Some(n);
            }
            "playresy" => {
                let n = uint(body).map_err(|_| AssError::InvalidHeader)?;
                if n == 0 {
                    return Err(AssError::InvalidHeader);
                }
                header.play_res_y = Some(n);
            }
            "wrapstyle" => {
                let n = uint(body).map_err(|_| AssError::InvalidHeader)?;
                if n > 3 {
                    return Err(AssError::InvalidHeader);
                }
                header.wrap_style = n as u8;
            }
            "scaledborderandshadow" => {
                header.scaled_border_and_shadow =
                    boolean(body).map_err(|_| AssError::InvalidHeader)?
            }
            "collisions" => {
                if body.eq_ignore_ascii_case("reverse") {
                    header.reverse_collisions = true;
                } else if !body.eq_ignore_ascii_case("normal") {
                    return Err(AssError::InvalidHeader);
                }
            }
            _ => {}
        }
    }
    if !saw_events {
        return Err(AssError::InvalidHeader);
    }
    let mut arena = StringArena::with_limits(MAX_INPUT_BYTES, MAX_CUES + MAX_RUNS + MAX_STYLES * 3);
    let mut styles = Vec::new();
    let mut names = BTreeMap::<String, usize>::new();
    let mut fields = Vec::new();
    sec = Section::Other;
    for line in crate::Lines::new(source) {
        let line = line.text.trim();
        if let Some(s) = section(line) {
            sec = s;
            if s == Section::AssStyles || s == Section::SsaStyles {
                fields = default_style_fields(s == Section::SsaStyles);
            }
            continue;
        }
        if !matches!(sec, Section::AssStyles | Section::SsaStyles) || line.starts_with(';') {
            continue;
        }
        let Some((key, body)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("format") {
            fields = format_fields(body, false)?;
        } else if key.trim().eq_ignore_ascii_case("style") {
            if styles.len() >= MAX_STYLES {
                return Err(AssError::StyleLimit);
            }
            let style = parse_style(
                body.trim(),
                &fields,
                sec == Section::SsaStyles,
                &mut arena,
                header.wrap_style,
            )?;
            names.insert(
                arena.get(style.name).unwrap_or("").to_string(),
                styles.len(),
            );
            styles.push(style);
        }
    }
    let mut cues = Vec::new();
    let mut runs = Vec::new();
    fields = default_event_fields();
    sec = Section::Other;
    let mut dialogue_count = 0usize;
    for line in crate::Lines::new(source) {
        // Do not trim the text field: leading/trailing spaces are subtitle data.
        let line = line.text.trim_start();
        if let Some(s) = section(line.trim_end()) {
            sec = s;
            continue;
        }
        if sec != Section::Events || line.starts_with(';') {
            continue;
        }
        let Some((key, body)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("format") {
            fields = format_fields(body, true)?;
            continue;
        }
        if !key.trim().eq_ignore_ascii_case("dialogue") {
            continue;
        }
        if dialogue_count >= MAX_CUES {
            return Err(AssError::CueLimit);
        }
        let order = dialogue_count as u32;
        dialogue_count += 1;
        let values: Vec<_> = body.trim_start().splitn(fields.len(), ',').collect();
        if values.len() != fields.len() {
            return Err(AssError::InvalidCue);
        }
        let get = |name: &str| {
            fields
                .iter()
                .position(|f| f == name)
                .map(|i| values[i].trim())
        };
        let start_ms = timer.scale(
            parse_ass_timestamp(get("start").ok_or(AssError::InvalidCue)?)
                .ok_or(AssError::InvalidTimestamp)?,
        )?;
        let end_ms = timer.scale(
            parse_ass_timestamp(get("end").ok_or(AssError::InvalidCue)?)
                .ok_or(AssError::InvalidTimestamp)?,
        )?;
        if start_ms >= end_ms {
            return Err(AssError::InvalidTimestamp);
        }
        let style_index = get("style")
            .and_then(|name| names.get(name).copied())
            .or_else(|| names.get("Default").copied());
        let base_style = style_index.map(|i| styles[i].text).unwrap_or_default();
        let mut layout = style_index.map(|i| styles[i].layout).unwrap_or(Layout {
            wrap_style: header.wrap_style,
            ..Layout::default()
        });
        for (key, margin) in [
            ("marginl", &mut layout.margins.left),
            ("marginr", &mut layout.margins.right),
            ("marginv", &mut layout.margins.vertical),
        ] {
            if let Some(v) = get(key).filter(|v| !v.is_empty()) {
                let n = uint(v).map_err(|_| AssError::InvalidCue)?;
                if n != 0 {
                    *margin = n;
                }
            }
        }
        let layer = get("layer")
            .map(|s| s.parse::<i32>().map_err(|_| AssError::InvalidCue))
            .transpose()?
            .unwrap_or(0);
        let mut cue_unsupported = UnsupportedFeatures::default();
        let mut effects = AssEffects::default();
        if get("effect").is_some_and(|s| !s.is_empty()) {
            cue_unsupported.insert(UnsupportedFeature::LegacyEffect);
        }
        let run_start = runs.len() as u32;
        let text = parse_text(
            values[values.len() - 1],
            base_style,
            &mut layout,
            &styles,
            &names,
            &mut arena,
            &mut runs,
            &mut cue_unsupported,
            &mut effects,
        )?;
        unsupported.extend(cue_unsupported);
        if text.is_empty() && effects.vector.is_none() {
            continue;
        }
        let text = intern(&mut arena, &text)?;
        cues.push(AssCue {
            start_ms,
            end_ms,
            layer,
            order,
            text,
            style_index: style_index.map(|i| i as u32),
            layout,
            runs: run_start..runs.len() as u32,
            unsupported: cue_unsupported,
            effects,
        });
        let used = arena.storage_bytes()
            + styles.capacity() * std::mem::size_of::<Style>()
            + cues.capacity() * std::mem::size_of::<AssCue>()
            + runs.capacity() * std::mem::size_of::<StyledRun>();
        if used > MAX_TRACK_BYTES {
            return Err(AssError::MemoryLimit);
        }
    }
    if cues.is_empty() {
        return Err(AssError::NoReadableCues);
    }
    let index = IntervalIndex::new(cues.iter().map(|c| (c.start_ms, c.end_ms)))
        .map_err(|_| AssError::InvalidTimestamp)?;
    let track = AssTrack {
        header,
        styles,
        cues,
        runs,
        arena,
        timeline,
        index,
        unsupported,
    };
    if track.storage_bytes() > MAX_TRACK_BYTES {
        return Err(AssError::MemoryLimit);
    }
    Ok(track)
}

#[derive(Clone)]
struct TextState {
    style: TextStyle,
    base_layout: Layout,
    drawing: bool,
    byte_start: usize,
    utf16_start: u32,
    utf16_len: u32,
    drawing_text: String,
}
fn flush(state: &mut TextState, text: &str, runs: &mut Vec<StyledRun>) -> Result<(), AssError> {
    if text.len() == state.byte_start {
        return Ok(());
    }
    if runs.len() >= MAX_RUNS {
        return Err(AssError::RunLimit);
    }
    runs.push(StyledRun {
        start_byte: state.byte_start as u32,
        end_byte: text.len() as u32,
        start_utf16: state.utf16_start,
        end_utf16: state.utf16_len,
        style: state.style,
    });
    state.byte_start = text.len();
    state.utf16_start = state.utf16_len;
    Ok(())
}
fn append(state: &mut TextState, text: &mut String, c: char) {
    if state.drawing {
        state.drawing_text.push(c);
    } else {
        text.push(c);
        state.utf16_len += c.len_utf16() as u32;
    }
}
#[allow(clippy::too_many_arguments)]
fn parse_text(
    source: &str,
    base: TextStyle,
    layout: &mut Layout,
    styles: &[Style],
    names: &BTreeMap<String, usize>,
    arena: &mut StringArena,
    runs: &mut Vec<StyledRun>,
    unsupported: &mut UnsupportedFeatures,
    effects: &mut AssEffects,
) -> Result<String, AssError> {
    let mut output = String::with_capacity(source.len());
    let mut state = TextState {
        style: base,
        base_layout: *layout,
        drawing: false,
        byte_start: 0,
        utf16_start: 0,
        utf16_len: 0,
        drawing_text: String::new(),
    };
    let mut i = 0;
    while i < source.len() {
        let c = source[i..]
            .chars()
            .next()
            .ok_or(AssError::InvalidOverride)?;
        if c == '{' {
            if let Some(end) = source[i + 1..].find('}') {
                let end = i + 1 + end;
                let old_style = state.style;
                // Flush before mutating state, but do not create gratuitous runs
                // for comments, layout-only overrides or unsupported tags.
                let mut next = TextState {
                    style: state.style,
                    base_layout: state.base_layout,
                    drawing: state.drawing,
                    byte_start: state.byte_start,
                    utf16_start: state.utf16_start,
                    utf16_len: state.utf16_len,
                    drawing_text: state.drawing_text.clone(),
                };
                apply_tags(
                    &source[i + 1..end],
                    &mut next,
                    base,
                    layout,
                    styles,
                    names,
                    arena,
                    unsupported,
                    effects,
                )?;
                if next.style != old_style {
                    flush(&mut state, &output, runs)?;
                }
                state.style = next.style;
                state.drawing = next.drawing;
                i = end + 1;
                continue;
            }
            // Legacy behavior: an unmatched opening brace is literal text.
        }
        if c == '\\' {
            let next_start = i + 1;
            if let Some(next) = source[next_start..].chars().next() {
                match next {
                    'N' | 'n' => {
                        append(&mut state, &mut output, '\n');
                        i = next_start + 1;
                        continue;
                    }
                    'h' => {
                        append(&mut state, &mut output, '\u{a0}');
                        i = next_start + 1;
                        continue;
                    }
                    '{' | '}' | '\\' => {
                        append(&mut state, &mut output, next);
                        i = next_start + next.len_utf8();
                        continue;
                    }
                    _ => {}
                }
            }
        }
        append(&mut state, &mut output, c);
        i += c.len_utf8();
    }
    flush(&mut state, &output, runs)?;
    if !state.drawing_text.trim().is_empty() {
        match parse_vector_path(&state.drawing_text) {
            Ok(mut path) if !path.polygons.is_empty() => {
                path.style = state.style;
                effects.vector = Some(path)
            }
            _ => unsupported.insert(UnsupportedFeature::VectorDrawing),
        }
    }
    Ok(output)
}
#[allow(clippy::too_many_arguments)]
fn apply_tags(
    tags: &str,
    state: &mut TextState,
    base: TextStyle,
    layout: &mut Layout,
    styles: &[Style],
    names: &BTreeMap<String, usize>,
    arena: &mut StringArena,
    unsupported: &mut UnsupportedFeatures,
    effects: &mut AssEffects,
) -> Result<(), AssError> {
    let mut i = 0;
    while let Some(next) = tags[i..].find('\\') {
        i += next + 1;
        let start = i;
        let mut depth = 0usize;
        while i < tags.len() {
            match tags.as_bytes()[i] {
                b'(' => {
                    depth += 1;
                    if depth > 16 {
                        return Err(AssError::InvalidOverride);
                    }
                }
                b')' => {
                    if depth == 0 {
                        return Err(AssError::InvalidOverride);
                    }
                    depth -= 1;
                }
                b'\\' if depth == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if depth != 0 {
            return Err(AssError::InvalidOverride);
        }
        let token = tags[start..i].trim();
        apply_tag(
            token,
            state,
            base,
            layout,
            styles,
            names,
            arena,
            unsupported,
            effects,
        )?;
    }
    Ok(())
}
fn point(value: &str) -> Result<Point, AssError> {
    let value = value
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .ok_or(AssError::InvalidOverride)?;
    let (x, y) = value.split_once(',').ok_or(AssError::InvalidOverride)?;
    Ok(Point {
        x: number(x).map_err(|_| AssError::InvalidOverride)?,
        y: number(y).map_err(|_| AssError::InvalidOverride)?,
    })
}

/// Parse the geometric part of ASS `\\move`. The renderer currently paints a
/// cue at one position per selected frame, so retaining the start point gives
/// a deterministic first-frame placement while the cue still reports Motion
/// for callers that can animate it later. Timed variants are accepted and
/// their timing fields are validated by the caller's normal numeric limits.
fn move_start(value: &str) -> Result<Point, AssError> {
    let inner = value
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .ok_or(AssError::InvalidOverride)?;
    let mut fields = inner.split(',').map(str::trim);
    let x = number(fields.next().ok_or(AssError::InvalidOverride)?)
        .map_err(|_| AssError::InvalidOverride)?;
    let y = number(fields.next().ok_or(AssError::InvalidOverride)?)
        .map_err(|_| AssError::InvalidOverride)?;
    let x2 = number(fields.next().ok_or(AssError::InvalidOverride)?)
        .map_err(|_| AssError::InvalidOverride)?;
    let y2 = number(fields.next().ok_or(AssError::InvalidOverride)?)
        .map_err(|_| AssError::InvalidOverride)?;
    if !x.is_finite() || !y.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return Err(AssError::InvalidOverride);
    }
    let rest: Vec<_> = fields.collect();
    if !rest.is_empty() && (rest.len() != 2 || rest.iter().any(|v| uint(v).is_err())) {
        return Err(AssError::InvalidOverride);
    }
    Ok(Point { x, y })
}
fn effect_fields(value: &str, count: usize) -> Result<Vec<u32>, AssError> {
    let inner = value
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .ok_or(AssError::InvalidOverride)?;
    let fields: Vec<_> = inner.split(',').map(str::trim).collect();
    if fields.len() != count {
        return Err(AssError::InvalidOverride);
    }
    fields
        .into_iter()
        .map(|v| uint(v).map_err(|_| AssError::InvalidOverride))
        .collect()
}
fn clip_rect(value: &str) -> Result<ClipRect, AssError> {
    let fields = effect_fields(value, 4)?;
    Ok(ClipRect {
        x1: fields[0] as f32,
        y1: fields[1] as f32,
        x2: fields[2] as f32,
        y2: fields[3] as f32,
    })
}

fn vector_number(token: Option<&str>) -> Result<f32, AssError> {
    let value = token.ok_or(AssError::InvalidOverride)?;
    let value = number(value).map_err(|_| AssError::InvalidOverride)?;
    if !value.is_finite() || value.abs() > 16_384.0 {
        return Err(AssError::InvalidOverride);
    }
    Ok(value)
}

/// Parse the common ASS drawing commands into bounded polygons. Cubic curves
/// are sampled into eight straight segments, which keeps the GPU path simple
/// and avoids unbounded tessellation work.
fn parse_vector_path(value: &str) -> Result<VectorPath, AssError> {
    if value.len() > 64 * 1024 {
        return Err(AssError::InvalidOverride);
    }
    let mut normalized = String::with_capacity(value.len().saturating_mul(2));
    for character in value.chars() {
        if character.is_ascii_alphabetic() {
            normalized.push(' ');
            normalized.push(character.to_ascii_lowercase());
            normalized.push(' ');
        } else {
            normalized.push(character);
        }
    }
    let mut tokens = normalized.split_whitespace();
    let mut command = None;
    let mut current = Vec::<Point>::new();
    let mut polygons = Vec::<Vec<Point>>::new();
    let mut total_points = 0usize;
    while let Some(token) = tokens.next() {
        if token.len() == 1 && token.as_bytes()[0].is_ascii_alphabetic() {
            command = Some(token.as_bytes()[0] as char);
            if matches!(command, Some('m' | 'n')) && current.len() >= 2 {
                total_points = total_points.saturating_add(current.len());
                polygons.push(std::mem::take(&mut current));
                if polygons.len() > 256 || total_points > 4096 {
                    return Err(AssError::InvalidOverride);
                }
            }
            if command == Some('c') {
                if let Some(first) = current.first().copied() {
                    if current.last().copied() != Some(first) {
                        current.push(first);
                    }
                }
                if current.len() >= 2 {
                    total_points = total_points.saturating_add(current.len());
                    polygons.push(std::mem::take(&mut current));
                }
                command = None;
                continue;
            }
            continue;
        }
        let Some(command_name) = command else {
            return Err(AssError::InvalidOverride);
        };
        let x = number(token).map_err(|_| AssError::InvalidOverride)?;
        if !x.is_finite() || x.abs() > 16_384.0 {
            return Err(AssError::InvalidOverride);
        }
        let read_point = |tokens: &mut std::str::SplitWhitespace<'_>| -> Result<Point, AssError> {
            Ok(Point {
                x,
                y: vector_number(tokens.next())?,
            })
        };
        match command_name {
            'm' | 'n' | 'l' | 'p' => {
                let point = read_point(&mut tokens)?;
                if command_name == 'm' {
                    if current.len() >= 2 {
                        total_points = total_points.saturating_add(current.len());
                        polygons.push(std::mem::take(&mut current));
                    }
                    current.push(point);
                    command = Some('l');
                } else {
                    current.push(point);
                }
            }
            'b' => {
                let p0 = current.last().copied().ok_or(AssError::InvalidOverride)?;
                let p1 = read_point(&mut tokens)?;
                let p2 = Point {
                    x: vector_number(tokens.next())?,
                    y: vector_number(tokens.next())?,
                };
                let p3 = Point {
                    x: vector_number(tokens.next())?,
                    y: vector_number(tokens.next())?,
                };
                for step in 1..=8 {
                    let t = step as f32 / 8.0;
                    let u = 1.0 - t;
                    current.push(Point {
                        x: u * u * u * p0.x
                            + 3.0 * u * u * t * p1.x
                            + 3.0 * u * t * t * p2.x
                            + t * t * t * p3.x,
                        y: u * u * u * p0.y
                            + 3.0 * u * u * t * p1.y
                            + 3.0 * u * t * t * p2.y
                            + t * t * t * p3.y,
                    });
                }
            }
            's' => {
                current.push(read_point(&mut tokens)?);
            }
            _ => return Err(AssError::InvalidOverride),
        }
        if current.len() > 4096 {
            return Err(AssError::InvalidOverride);
        }
    }
    if current.len() >= 2 {
        total_points = total_points.saturating_add(current.len());
        polygons.push(current);
    }
    if polygons.len() > 256 || total_points > 4096 {
        return Err(AssError::InvalidOverride);
    }
    Ok(VectorPath {
        polygons,
        style: TextStyle::default(),
    })
}

fn split_transform_args(value: &str) -> Result<Vec<&str>, AssError> {
    let inner = value
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .ok_or(AssError::InvalidOverride)?;
    let mut args = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, character) in inner.char_indices() {
        match character {
            '(' => depth = depth.saturating_add(1),
            ')' => depth = depth.checked_sub(1).ok_or(AssError::InvalidOverride)?,
            ',' if depth == 0 => {
                args.push(inner[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(AssError::InvalidOverride);
    }
    args.push(inner[start..].trim());
    if args.is_empty() || args.len() > 8 {
        return Err(AssError::InvalidOverride);
    }
    Ok(args)
}

#[allow(clippy::too_many_arguments)]
fn parse_transform(
    value: &str,
    state: &TextState,
    base: TextStyle,
    layout: &mut Layout,
    styles: &[Style],
    names: &BTreeMap<String, usize>,
    arena: &mut StringArena,
) -> Result<AssTransform, AssError> {
    let args = split_transform_args(value)?;
    let mut start_ms = 0u32;
    let mut end_ms = u32::MAX;
    let mut acceleration = 1.0f32;
    let mut tags = args.last().copied().unwrap_or("");
    let numeric = |value: &str| value.parse::<u32>().ok();
    if args.len() >= 3 {
        let (Some(start), Some(end)) = (numeric(args[0]), numeric(args[1])) else {
            return Err(AssError::InvalidOverride);
        };
        start_ms = start;
        end_ms = end.max(start_ms);
        if args.len() >= 4 {
            acceleration = args[2]
                .parse::<f32>()
                .map_err(|_| AssError::InvalidOverride)?;
            if !acceleration.is_finite() || !(0.0..=16.0).contains(&acceleration) {
                return Err(AssError::InvalidOverride);
            }
            tags = args[3];
        } else {
            tags = args[2];
        }
    }
    if !tags.starts_with('\\') || tags.contains("\\t") {
        return Err(AssError::InvalidOverride);
    }
    let mut target = state.clone();
    let mut ignored = UnsupportedFeatures::default();
    let mut nested_effects = AssEffects::default();
    apply_tags(
        tags,
        &mut target,
        base,
        layout,
        styles,
        names,
        arena,
        &mut ignored,
        &mut nested_effects,
    )?;
    if !ignored.is_empty() || nested_effects.vector.is_some() || nested_effects.transform.is_some()
    {
        return Err(AssError::InvalidOverride);
    }
    Ok(AssTransform {
        start_ms,
        end_ms,
        acceleration,
        from: state.style,
        to: target.style,
    })
}
#[allow(clippy::too_many_arguments)]
fn apply_tag(
    token: &str,
    state: &mut TextState,
    base: TextStyle,
    layout: &mut Layout,
    styles: &[Style],
    names: &BTreeMap<String, usize>,
    arena: &mut StringArena,
    unsupported: &mut UnsupportedFeatures,
    effects: &mut AssEffects,
) -> Result<(), AssError> {
    // Longest names precede their prefixes; parentheses hide nested transform tags.
    const TAGS: &[&str] = &[
        "iclip", "alpha", "xbord", "ybord", "xshad", "yshad", "fscx", "fscy", "fade", "move",
        "clip", "bord", "shad", "blur", "frx", "fry", "frz", "fsp", "pos", "org", "fad", "pbo",
        "1c", "2c", "3c", "4c", "1a", "2a", "3a", "4a", "an", "fn", "fs", "be", "kf", "ko", "kt",
        "fr", "a", "b", "i", "u", "s", "c", "r", "p", "q", "k", "K", "t",
    ];
    let found = TAGS.iter().find(|&&name| {
        token.starts_with(name) && {
            let suffix = &token[name.len()..];
            matches!(name, "fn" | "r")
                || suffix
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphabetic())
        }
    });
    let Some(&tag) = found else {
        unsupported.insert(UnsupportedFeature::UnknownOverride);
        return Ok(());
    };
    let value = token[tag.len()..].trim();
    let n = |v: &str| number(v).map_err(|_| AssError::InvalidOverride);
    let positive_n = |v: &str| positive(v, true).map_err(|_| AssError::InvalidOverride);
    let reset_n = |v: &str, fallback: f32| if v.is_empty() { Ok(fallback) } else { n(v) };
    match tag {
        "fn" => {
            state.style.font = if value.is_empty() {
                base.font
            } else {
                Some(intern(arena, value)?)
            }
        }
        "fs" => {
            let size = if value.is_empty() {
                base.font_size
            } else {
                let size = if value.starts_with(['+', '-']) {
                    state.style.font_size.unwrap_or(20.0) + n(value)?
                } else {
                    n(value)?
                };
                if size <= 0.0 {
                    return Err(AssError::InvalidOverride);
                }
                Some(size)
            };
            state.style.font_size = size;
        }
        "b" | "i" | "u" | "s" => {
            let fallback = match tag {
                "b" => base.bold,
                "i" => base.italic,
                "u" => base.underline,
                _ => base.strikeout,
            };
            let enabled = if value.is_empty() {
                fallback
            } else {
                n(value)? != 0.0
            };
            match tag {
                "b" => state.style.bold = enabled,
                "i" => state.style.italic = enabled,
                "u" => state.style.underline = enabled,
                _ => state.style.strikeout = enabled,
            }
        }
        "c" | "1c" | "2c" | "3c" | "4c" => {
            let fallback = match tag {
                "2c" => base.secondary,
                "3c" => base.outline,
                "4c" => base.background,
                _ => base.primary,
            };
            let channel = match tag {
                "2c" => &mut state.style.secondary,
                "3c" => &mut state.style.outline,
                "4c" => &mut state.style.background,
                _ => &mut state.style.primary,
            };
            let parsed = if value.is_empty() {
                fallback
            } else {
                color(value, false).map_err(|_| AssError::InvalidOverride)?
            };
            // Inline color controls BGR only. Opacity is independently controlled by \alpha/\1a.
            channel.r = parsed.r;
            channel.g = parsed.g;
            channel.b = parsed.b;
        }
        "alpha" | "1a" | "2a" | "3a" | "4a" => {
            let alpha = if value.is_empty() {
                None
            } else {
                let raw = raw_color(value).map_err(|_| AssError::InvalidOverride)?;
                if raw > 255 {
                    return Err(AssError::InvalidOverride);
                }
                Some(255 - raw as u8)
            };
            if tag == "alpha" || tag == "1a" {
                state.style.primary.a = alpha.unwrap_or(base.primary.a);
            }
            if tag == "alpha" || tag == "2a" {
                state.style.secondary.a = alpha.unwrap_or(base.secondary.a);
            }
            if tag == "alpha" || tag == "3a" {
                state.style.outline.a = alpha.unwrap_or(base.outline.a);
            }
            if tag == "alpha" || tag == "4a" {
                state.style.background.a = alpha.unwrap_or(base.background.a);
            }
        }
        "r" => {
            let selected = if value.is_empty() {
                None
            } else {
                names.get(value).map(|&i| &styles[i])
            };
            state.style = selected.map(|style| style.text).unwrap_or(base);
            let reset_layout = selected
                .map(|style| style.layout)
                .unwrap_or(state.base_layout);
            layout.alignment = reset_layout.alignment;
            layout.wrap_style = reset_layout.wrap_style;
            // Dialogue margins and explicit position/origin are cue-level
            // placement, not text-run style overrides; retain them on reset.
            state.drawing = false;
        }
        "an" => {
            layout.alignment = alignment(value, false).map_err(|_| AssError::InvalidOverride)?
        }
        "a" => layout.alignment = alignment(value, true).map_err(|_| AssError::InvalidOverride)?,
        "q" => {
            let q = uint(value).map_err(|_| AssError::InvalidOverride)?;
            if q > 3 {
                return Err(AssError::InvalidOverride);
            }
            layout.wrap_style = q as u8;
        }
        "pos" => layout.position = Some(point(value)?),
        "org" => layout.origin = Some(point(value)?),
        "p" => {
            let level = uint(value).map_err(|_| AssError::InvalidOverride)?;
            state.drawing = level != 0;
        }
        "bord" => {
            let n = positive_n(value)?;
            state.style.border_x = n;
            state.style.border_y = n;
        }
        "xbord" => state.style.border_x = positive_n(value)?,
        "ybord" => state.style.border_y = positive_n(value)?,
        "shad" => {
            let n = n(value)?;
            state.style.shadow_x = n;
            state.style.shadow_y = n;
        }
        "xshad" => state.style.shadow_x = n(value)?,
        "yshad" => state.style.shadow_y = n(value)?,
        "fscx" => state.style.scale_x = positive_n(value)?,
        "fscy" => state.style.scale_y = positive_n(value)?,
        "fsp" => state.style.spacing = reset_n(value, base.spacing)?,
        "fr" | "frz" => state.style.rotation_z = reset_n(value, base.rotation_z)?,
        "move" => {
            // Preserve the start position for the static renderer. A later
            // frame-aware renderer can use the same parsed coordinates to
            // interpolate toward the end point without reparsing subtitle text.
            let from = move_start(value)?;
            let inner = value
                .strip_prefix('(')
                .and_then(|v| v.strip_suffix(')'))
                .ok_or(AssError::InvalidOverride)?;
            let fields: Vec<_> = inner.split(',').map(str::trim).collect();
            let to = Point {
                x: number(fields[2]).map_err(|_| AssError::InvalidOverride)?,
                y: number(fields[3]).map_err(|_| AssError::InvalidOverride)?,
            };
            let (start_ms, end_ms) = if fields.len() == 6 {
                (
                    Some(uint(fields[4]).map_err(|_| AssError::InvalidOverride)?),
                    Some(uint(fields[5]).map_err(|_| AssError::InvalidOverride)?),
                )
            } else {
                (None, None)
            };
            layout.position = Some(from);
            effects.motion = Some(Motion {
                from,
                to,
                start_ms,
                end_ms,
            });
        }
        "t" => match parse_transform(value, state, base, layout, styles, names, arena) {
            Ok(transform) => effects.transform = Some(transform),
            Err(_) => unsupported.insert(UnsupportedFeature::Transform),
        },
        "k" | "K" | "kf" | "ko" | "kt" => {
            let duration = uint(value).map_err(|_| AssError::InvalidOverride)?;
            effects.karaoke.push((
                match tag {
                    "K" => 1,
                    "kf" => 2,
                    "ko" => 3,
                    "kt" => 4,
                    _ => 0,
                },
                duration,
            ));
        }
        "fad" => {
            let fields = effect_fields(value, 2)?;
            effects.fade_in_ms = fields[0];
            effects.fade_out_ms = fields[1];
        }
        "fade" => {
            let fields = effect_fields(value, 7)?;
            effects.fade = Some(fields.try_into().map_err(|_| AssError::InvalidOverride)?);
        }
        "clip" | "iclip" => {
            effects.clip = Some(clip_rect(value)?);
            effects.inverse_clip = tag == "iclip";
        }
        "frx" | "fry" => {
            let angle = n(value)?;
            if tag == "frx" {
                effects.rotation_x = angle;
            } else {
                effects.rotation_y = angle;
            }
        }
        "blur" | "be" => {
            effects.blur = positive_n(value)?;
        }
        "pbo" => unsupported.insert(UnsupportedFeature::VectorDrawing),
        _ => unsupported.insert(UnsupportedFeature::UnknownOverride),
    }
    Ok(())
}
