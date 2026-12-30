//! Bounded structured text input for the existing ASS render/timeline owner.
//! Text is never round-tripped through HTML or ASS override syntax. Broadcast
//! and XML parsers can append source styles without reparsing during rendering.
use super::*;

pub const MAX_CUE_BYTES: usize = 64 * 1024;
const MAX_CUE_RUNS: usize = 4096;
const MAX_FONT_BYTES: usize = 256;

pub fn default_style() -> TextStyle {
    TextStyle {
        font_size: Some(32.0),
        border_x: 1.5,
        border_y: 1.5,
        shadow_x: 1.0,
        shadow_y: 1.0,
        ..TextStyle::default()
    }
}
pub fn default_layout() -> Layout {
    Layout {
        margins: Margins {
            left: 51,
            right: 51,
            vertical: 43,
        },
        ..Layout::default()
    }
}

#[derive(Default)]
pub struct CueBuilder {
    text: String,
    runs: Vec<StyledRun>,
    utf16: u32,
}
impl CueBuilder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }
    pub fn append(&mut self, text: &str, style: TextStyle) -> Result<(), AssError> {
        if text.is_empty() {
            return Ok(());
        }
        if self
            .text
            .len()
            .checked_add(text.len())
            .is_none_or(|len| len > MAX_CUE_BYTES)
        {
            return Err(AssError::MemoryLimit);
        }
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(AssError::InvalidCue);
        }
        let merge = self.runs.last().is_some_and(|run| run.style == style);
        if !merge && self.runs.len() == MAX_CUE_RUNS {
            return Err(AssError::RunLimit);
        }
        let count = text.encode_utf16().count() as u32;
        let start_byte = self.text.len() as u32;
        let start_utf16 = self.utf16;
        self.text.push_str(text);
        self.utf16 += count;
        if merge {
            let run = self.runs.last_mut().ok_or(AssError::InvalidCue)?;
            run.end_byte = self.text.len() as u32;
            run.end_utf16 = self.utf16;
        } else {
            self.runs.push(StyledRun {
                start_byte,
                end_byte: self.text.len() as u32,
                start_utf16,
                end_utf16: self.utf16,
                style,
            });
        }
        Ok(())
    }
    pub fn append_char(&mut self, character: char, style: TextStyle) -> Result<(), AssError> {
        let mut buffer = [0; 4];
        self.append(character.encode_utf8(&mut buffer), style)
    }
}

pub struct Builder {
    header: Header,
    arena: StringArena,
    cues: Vec<AssCue>,
    runs: Vec<StyledRun>,
    fonts: BTreeMap<String, StringId>,
    timeline: Timeline,
}
impl Builder {
    pub fn new(timeline: Timeline) -> Self {
        Self {
            header: Header {
                play_res_x: Some(1280),
                play_res_y: Some(720),
                ..Header::default()
            },
            arena: StringArena::with_limits(MAX_INPUT_BYTES, MAX_CUES + MAX_STYLES),
            cues: Vec::new(),
            runs: Vec::new(),
            fonts: BTreeMap::new(),
            timeline,
        }
    }
    pub fn resolution(&mut self, width: u32, height: u32) -> Result<(), AssError> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(AssError::InvalidHeader);
        }
        self.header.play_res_x = Some(width);
        self.header.play_res_y = Some(height);
        Ok(())
    }
    pub fn font(&mut self, name: &str) -> Result<StringId, AssError> {
        if name.is_empty() || name.len() > MAX_FONT_BYTES || name.chars().any(char::is_control) {
            return Err(AssError::InvalidStyle);
        }
        if let Some(&id) = self.fonts.get(name) {
            return Ok(id);
        }
        if self.fonts.len() == MAX_STYLES {
            return Err(AssError::StyleLimit);
        }
        let id = self.arena.intern(name).map_err(|_| AssError::MemoryLimit)?;
        self.fonts.insert(name.to_owned(), id);
        Ok(id)
    }
    pub fn push(
        &mut self,
        start_ms: u64,
        end_ms: u64,
        cue: CueBuilder,
        layout: Layout,
    ) -> Result<(), AssError> {
        if start_ms >= end_ms {
            return Err(AssError::InvalidTimestamp);
        }
        if cue.is_empty() {
            return Ok(());
        }
        if self.cues.len() == MAX_CUES {
            return Err(AssError::CueLimit);
        }
        if self
            .runs
            .len()
            .checked_add(cue.runs.len())
            .is_none_or(|len| len > MAX_RUNS)
        {
            return Err(AssError::RunLimit);
        }
        if !(1..=9).contains(&layout.alignment)
            || [layout.position, layout.origin]
                .into_iter()
                .flatten()
                .any(|p| {
                    !p.x.is_finite()
                        || !p.y.is_finite()
                        || p.x.abs() > 1_000_000.0
                        || p.y.abs() > 1_000_000.0
                })
            || [
                layout.margins.left,
                layout.margins.right,
                layout.margins.vertical,
            ]
            .into_iter()
            .any(|n| n > 1_000_000)
            || layout.wrap_style > 3
        {
            return Err(AssError::InvalidStyle);
        }
        for run in &cue.runs {
            let style = run.style;
            if style
                .font
                .is_some_and(|font| self.arena.get(font).is_none())
                || style
                    .font_size
                    .is_some_and(|size| !size.is_finite() || size <= 0.0 || size > 1024.0)
                || [
                    style.scale_x,
                    style.scale_y,
                    style.spacing,
                    style.rotation_z,
                    style.border_x,
                    style.border_y,
                    style.shadow_x,
                    style.shadow_y,
                ]
                .into_iter()
                .any(|n| !n.is_finite() || n.abs() > 1_000_000.0)
                || style.scale_x < 0.0
                || style.scale_y < 0.0
                || !matches!(style.border_style, 1 | 3)
            {
                return Err(AssError::InvalidStyle);
            }
        }
        let text = self
            .arena
            .intern(&cue.text)
            .map_err(|_| AssError::MemoryLimit)?;
        let first = self.runs.len() as u32;
        self.runs.extend(cue.runs);
        self.cues.push(AssCue {
            start_ms,
            end_ms,
            layer: 0,
            order: self.cues.len() as u32,
            text,
            style_index: None,
            layout,
            runs: first..self.runs.len() as u32,
            unsupported: UnsupportedFeatures::default(),
            effects: Default::default(),
        });
        if self.retained_bytes() > MAX_TRACK_BYTES {
            return Err(AssError::MemoryLimit);
        }
        Ok(())
    }
    fn retained_bytes(&self) -> usize {
        self.arena.storage_bytes()
            + self.cues.capacity() * std::mem::size_of::<AssCue>()
            + self.runs.capacity() * std::mem::size_of::<StyledRun>()
    }
    pub fn finish(self) -> Result<AssTrack, AssError> {
        if self.cues.is_empty() {
            return Err(AssError::NoReadableCues);
        }
        let index = IntervalIndex::new(self.cues.iter().map(|cue| (cue.start_ms, cue.end_ms)))
            .map_err(|_| AssError::InvalidTimestamp)?;
        let track = AssTrack {
            header: self.header,
            styles: Vec::new(),
            cues: self.cues,
            runs: self.runs,
            arena: self.arena,
            timeline: self.timeline,
            index,
            unsupported: UnsupportedFeatures::default(),
        };
        if track.storage_bytes() > MAX_TRACK_BYTES {
            return Err(AssError::MemoryLimit);
        }
        Ok(track)
    }
}

#[derive(Clone)]
struct TtmlStyleSpec {
    style: TextStyle,
    layout: Layout,
    font_name: Option<String>,
    refs: Vec<String>,
    mask: u32,
}
const TT_FONT: u32 = 1 << 0;
const TT_SIZE: u32 = 1 << 1;
const TT_PRIMARY: u32 = 1 << 2;
const TT_BACKGROUND: u32 = 1 << 3;
const TT_BOLD: u32 = 1 << 4;
const TT_ITALIC: u32 = 1 << 5;
const TT_UNDERLINE: u32 = 1 << 6;
const TT_ALIGN: u32 = 1 << 7;

impl TtmlStyleSpec {
    fn base() -> Self {
        Self {
            style: default_style(),
            layout: default_layout(),
            font_name: None,
            refs: Vec::new(),
            mask: 0,
        }
    }
    fn merge(&mut self, source: &Self) {
        if source.mask & TT_FONT != 0 {
            self.font_name = source.font_name.clone();
            self.mask |= TT_FONT;
        }
        if source.mask & TT_SIZE != 0 {
            self.style.font_size = source.style.font_size;
            self.mask |= TT_SIZE;
        }
        if source.mask & TT_PRIMARY != 0 {
            self.style.primary = source.style.primary;
            self.mask |= TT_PRIMARY;
        }
        if source.mask & TT_BACKGROUND != 0 {
            self.style.background = source.style.background;
            self.mask |= TT_BACKGROUND;
        }
        if source.mask & TT_BOLD != 0 {
            self.style.bold = source.style.bold;
            self.mask |= TT_BOLD;
        }
        if source.mask & TT_ITALIC != 0 {
            self.style.italic = source.style.italic;
            self.mask |= TT_ITALIC;
        }
        if source.mask & TT_UNDERLINE != 0 {
            self.style.underline = source.style.underline;
            self.mask |= TT_UNDERLINE;
        }
        if source.mask & TT_ALIGN != 0 {
            self.layout.alignment = source.layout.alignment;
            self.mask |= TT_ALIGN;
        }
    }
}

fn xml_local(name: &[u8]) -> &[u8] {
    name.rsplit(|byte| *byte == b':').next().unwrap_or(name)
}
fn xml_attr(
    start: &quick_xml::events::BytesStart<'_>,
    wanted: &[u8],
) -> Result<Option<String>, AssError> {
    for value in start.attributes().with_checks(true) {
        let value = value.map_err(|_| AssError::InvalidCue)?;
        if xml_local(value.key.as_ref()) == wanted {
            return Ok(Some(
                value
                    .unescape_value()
                    .map_err(|_| AssError::InvalidCue)?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}
fn parse_ttml_color(value: &str) -> Option<Rgba> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        let digits = match hex.len() {
            3 => {
                let mut expanded = String::with_capacity(6);
                for byte in hex.bytes() {
                    expanded.extend([byte as char, byte as char]);
                }
                expanded
            }
            6 | 8 => hex.to_owned(),
            _ => return None,
        };
        let parse = |range: std::ops::Range<usize>| u8::from_str_radix(&digits[range], 16).ok();
        return Some(Rgba {
            r: parse(0..2)?,
            g: parse(2..4)?,
            b: parse(4..6)?,
            a: if digits.len() == 8 { parse(6..8)? } else { 255 },
        });
    }
    let lower = value.to_ascii_lowercase();
    let named = match lower.as_str() {
        "white" => [255, 255, 255, 255],
        "black" => [0, 0, 0, 255],
        "red" => [255, 0, 0, 255],
        "green" => [0, 128, 0, 255],
        "blue" => [0, 0, 255, 255],
        "cyan" | "aqua" => [0, 255, 255, 255],
        "yellow" => [255, 255, 0, 255],
        "magenta" | "fuchsia" => [255, 0, 255, 255],
        "transparent" => [0, 0, 0, 0],
        _ => return None,
    };
    Some(Rgba {
        r: named[0],
        g: named[1],
        b: named[2],
        a: named[3],
    })
}
fn parse_ttml_font_size(value: &str) -> Option<f32> {
    let value = value.trim().to_ascii_lowercase();
    let factor = if value.ends_with("px") {
        1.0
    } else if value.ends_with("em") {
        32.0
    } else if value.ends_with('%') {
        0.32
    } else {
        1.0
    };
    let number = value
        .trim_end_matches("px")
        .trim_end_matches("em")
        .trim_end_matches('%')
        .trim()
        .parse::<f32>()
        .ok()?;
    (number.is_finite() && number > 0.0).then_some((number * factor).clamp(1.0, 1024.0))
}
fn ttml_spec(start: &quick_xml::events::BytesStart<'_>) -> Result<TtmlStyleSpec, AssError> {
    let mut spec = TtmlStyleSpec::base();
    if let Some(value) = xml_attr(start, b"style")? {
        spec.refs = value
            .split_whitespace()
            .take(16)
            .map(str::to_owned)
            .collect();
    }
    for value in start.attributes().with_checks(true) {
        let value = value.map_err(|_| AssError::InvalidCue)?;
        let key = xml_local(value.key.as_ref());
        let value = value.unescape_value().map_err(|_| AssError::InvalidCue)?;
        match key {
            b"color" => {
                spec.style.primary = parse_ttml_color(&value).ok_or(AssError::InvalidStyle)?;
                spec.mask |= TT_PRIMARY;
            }
            b"backgroundColor" => {
                spec.style.background = parse_ttml_color(&value).ok_or(AssError::InvalidStyle)?;
                spec.mask |= TT_BACKGROUND;
            }
            b"fontFamily" => {
                if value.len() > MAX_FONT_BYTES {
                    return Err(AssError::InvalidStyle);
                }
                spec.font_name = Some(value.into_owned());
                spec.mask |= TT_FONT;
            }
            b"fontSize" => {
                spec.style.font_size =
                    Some(parse_ttml_font_size(&value).ok_or(AssError::InvalidStyle)?);
                spec.mask |= TT_SIZE;
            }
            b"fontStyle" => {
                spec.style.italic =
                    matches!(value.to_ascii_lowercase().as_str(), "italic" | "oblique");
                spec.mask |= TT_ITALIC;
            }
            b"fontWeight" => {
                spec.style.bold = value.eq_ignore_ascii_case("bold");
                spec.mask |= TT_BOLD;
            }
            b"textDecoration" => {
                spec.style.underline = value.to_ascii_lowercase().contains("underline");
                spec.mask |= TT_UNDERLINE;
            }
            b"textAlign" => {
                spec.layout.alignment = match value.to_ascii_lowercase().as_str() {
                    "left" | "start" => 1,
                    "right" | "end" => 3,
                    _ => 2,
                };
                spec.mask |= TT_ALIGN;
            }
            b"opacity" => {
                let alpha = value
                    .parse::<f32>()
                    .map_err(|_| AssError::InvalidStyle)?
                    .clamp(0.0, 1.0);
                spec.style.primary.a = (f32::from(spec.style.primary.a) * alpha) as u8;
                spec.style.background.a = (f32::from(spec.style.background.a) * alpha) as u8;
                spec.mask |= TT_PRIMARY | TT_BACKGROUND;
            }
            _ => {}
        }
    }
    Ok(spec)
}
fn ttml_resolve(
    name: &str,
    styles: &BTreeMap<String, TtmlStyleSpec>,
    depth: usize,
) -> TtmlStyleSpec {
    if depth >= 16 {
        return TtmlStyleSpec::base();
    }
    let Some(source) = styles.get(name) else {
        return TtmlStyleSpec::base();
    };
    let mut output = TtmlStyleSpec::base();
    for parent in &source.refs {
        output.merge(&ttml_resolve(parent, styles, depth + 1));
    }
    output.merge(source);
    output
}
fn ttml_runtime(
    spec: &TtmlStyleSpec,
    owner: &mut Builder,
) -> Result<(TextStyle, Layout), AssError> {
    let mut style = spec.style;
    if let Some(font) = spec.font_name.as_deref() {
        style.font = Some(owner.font(font)?);
    }
    Ok((style, spec.layout))
}
fn parse_ttml_time(value: &str, frame_rate: u64, tick_rate: u64) -> Result<u64, AssError> {
    let value = value.trim();
    let decimal = |text: &str| -> Result<f64, AssError> {
        let number = text
            .replace(',', ".")
            .parse::<f64>()
            .map_err(|_| AssError::InvalidTimestamp)?;
        if !number.is_finite() || number < 0.0 || number > 86_400.0 * 10.0 {
            return Err(AssError::InvalidTimestamp);
        }
        Ok(number)
    };
    let milliseconds = if value.contains(':') {
        let parts: Vec<_> = value.split(':').collect();
        if parts.len() == 3 {
            (decimal(parts[0])? * 3_600_000.0
                + decimal(parts[1])? * 60_000.0
                + decimal(parts[2])? * 1_000.0) as u64
        } else if parts.len() == 4 {
            let frames = decimal(parts[3])?;
            let base = (decimal(parts[0])? * 3_600_000.0
                + decimal(parts[1])? * 60_000.0
                + decimal(parts[2])? * 1_000.0) as u64;
            base.saturating_add((frames * 1000.0 / frame_rate.max(1) as f64) as u64)
        } else {
            return Err(AssError::InvalidTimestamp);
        }
    } else {
        let (number, unit) = if let Some(value) = value.strip_suffix("ms") {
            (value, "ms")
        } else {
            value.split_at(value.len().saturating_sub(1))
        };
        let number = decimal(number)?;
        match unit {
            "h" => (number * 3_600_000.0) as u64,
            "m" => (number * 60_000.0) as u64,
            "s" => (number * 1_000.0) as u64,
            "ms" => number as u64,
            "f" => (number * 1000.0 / frame_rate.max(1) as f64) as u64,
            "t" => (number * 1000.0 / tick_rate.max(1) as f64) as u64,
            _ => return Err(AssError::InvalidTimestamp),
        }
    };
    Ok(milliseconds)
}

/// Parse the subset of TTML used by the original subtitle importer. DTDs and
/// external entities are rejected; nested spans/styles are flattened into
/// bounded source runs for the existing glyph renderer.
pub fn parse_ttml_track(input: &[u8], timeline: Timeline) -> Result<AssTrack, AssError> {
    use quick_xml::{events::Event, Reader};
    if input.len() > MAX_INPUT_BYTES {
        return Err(AssError::InputTooLarge);
    }
    let input = input.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(input);
    std::str::from_utf8(input).map_err(|_| AssError::InvalidUtf8)?;
    let mut reader = Reader::from_reader(input);
    reader.config_mut().trim_text(false);
    let mut bytes = Vec::new();
    let mut owner = Builder::new(timeline);
    let mut styles = BTreeMap::new();
    let mut active: Option<(
        u64,
        Option<u64>,
        Option<u64>,
        CueBuilder,
        Layout,
        Vec<(TextStyle, Layout)>,
    )> = None;
    let mut depth = 0usize;
    let mut events = 0usize;
    let mut frame_rate = 25;
    let mut tick_rate = 1;
    loop {
        events += 1;
        if events > 200_000 {
            return Err(AssError::MemoryLimit);
        }
        let event = reader
            .read_event_into(&mut bytes)
            .map_err(|_| AssError::InvalidCue)?;
        match event {
            Event::Start(start) => {
                depth += 1;
                if depth > 128 {
                    return Err(AssError::MemoryLimit);
                }
                let local = start.local_name();
                let name = xml_local(local.as_ref());
                if name == b"tt" {
                    if let Some(rate) =
                        xml_attr(&start, b"frameRate")?.and_then(|v| v.parse::<u64>().ok())
                    {
                        frame_rate = rate.clamp(1, 240);
                    }
                    if let Some(rate) =
                        xml_attr(&start, b"tickRate")?.and_then(|v| v.parse::<u64>().ok())
                    {
                        tick_rate = rate.clamp(1, 100_000);
                    }
                } else if name == b"style" {
                    if let Some(id) = xml_attr(&start, b"id")? {
                        styles.insert(id, ttml_spec(&start)?);
                    }
                } else if name == b"p" {
                    if active.is_some() {
                        return Err(AssError::InvalidCue);
                    }
                    let spec = ttml_spec(&start)?;
                    let mut resolved = TtmlStyleSpec::base();
                    for reference in &spec.refs {
                        resolved.merge(&ttml_resolve(reference, &styles, 0));
                    }
                    resolved.merge(&spec);
                    let (style, layout) = ttml_runtime(&resolved, &mut owner)?;
                    let begin = xml_attr(&start, b"begin")?
                        .map(|v| parse_ttml_time(&v, frame_rate, tick_rate))
                        .transpose()?
                        .unwrap_or(0);
                    let end = xml_attr(&start, b"end")?
                        .map(|v| parse_ttml_time(&v, frame_rate, tick_rate))
                        .transpose()?;
                    let dur = xml_attr(&start, b"dur")?
                        .map(|v| parse_ttml_time(&v, frame_rate, tick_rate))
                        .transpose()?;
                    active = Some((
                        begin,
                        end,
                        dur,
                        CueBuilder::new(),
                        layout,
                        vec![(style, layout)],
                    ));
                } else if name == b"span" {
                    if let Some((_, _, _, _, _, stack)) = active.as_mut() {
                        let spec = ttml_spec(&start)?;
                        let parent = stack.last().copied().ok_or(AssError::InvalidCue)?;
                        let mut combined = TtmlStyleSpec::base();
                        combined.style = parent.0;
                        combined.layout = parent.1;
                        combined.mask = TT_FONT
                            | TT_SIZE
                            | TT_PRIMARY
                            | TT_BACKGROUND
                            | TT_BOLD
                            | TT_ITALIC
                            | TT_UNDERLINE
                            | TT_ALIGN;
                        for reference in &spec.refs {
                            combined.merge(&ttml_resolve(reference, &styles, 0));
                        }
                        combined.merge(&spec);
                        let (style, layout) = ttml_runtime(&combined, &mut owner)?;
                        stack.push((style, layout));
                    }
                } else if name == b"br" {
                    if let Some((_, _, _, cue, _, stack)) = active.as_mut() {
                        cue.append("\n", stack.last().ok_or(AssError::InvalidCue)?.0)?;
                    }
                }
            }
            Event::Empty(start) => {
                let local = start.local_name();
                let name = xml_local(local.as_ref());
                if name == b"style" {
                    if let Some(id) = xml_attr(&start, b"id")? {
                        styles.insert(id, ttml_spec(&start)?);
                    }
                } else if name == b"br" {
                    if let Some((_, _, _, cue, _, stack)) = active.as_mut() {
                        cue.append("\n", stack.last().ok_or(AssError::InvalidCue)?.0)?;
                    }
                }
            }
            Event::End(end) => {
                let local = end.local_name();
                let name = xml_local(local.as_ref());
                if name == b"span" {
                    if let Some((_, _, _, _, _, stack)) = active.as_mut() {
                        if stack.len() > 1 {
                            stack.pop();
                        }
                    }
                } else if name == b"p" {
                    if let Some((start, end, dur, cue, layout, _)) = active.take() {
                        let finish = end
                            .or_else(|| dur.and_then(|duration| start.checked_add(duration)))
                            .ok_or(AssError::InvalidTimestamp)?;
                        owner.push(start, finish, cue, layout)?;
                    }
                }
                depth = depth.checked_sub(1).ok_or(AssError::InvalidCue)?;
            }
            Event::Text(text) => {
                if let Some((_, _, _, cue, _, stack)) = active.as_mut() {
                    cue.append(
                        &text.unescape().map_err(|_| AssError::InvalidCue)?,
                        stack.last().ok_or(AssError::InvalidCue)?.0,
                    )?;
                }
            }
            Event::CData(text) => {
                if let Some((_, _, _, cue, _, stack)) = active.as_mut() {
                    cue.append(
                        std::str::from_utf8(text.as_ref()).map_err(|_| AssError::InvalidUtf8)?,
                        stack.last().ok_or(AssError::InvalidCue)?.0,
                    )?;
                }
            }
            Event::DocType(_) => return Err(AssError::InvalidCue),
            Event::Eof => break,
            _ => {}
        }
        bytes.clear();
    }
    if active.is_some() {
        return Err(AssError::InvalidCue);
    }
    owner.finish()
}

fn scc_time(value: &str) -> Result<u64, AssError> {
    let parts: Vec<_> = value.split(':').collect();
    if parts.len() != 4 {
        return Err(AssError::InvalidTimestamp);
    }
    let h = parts[0]
        .parse::<u64>()
        .map_err(|_| AssError::InvalidTimestamp)?;
    let m = parts[1]
        .parse::<u64>()
        .map_err(|_| AssError::InvalidTimestamp)?;
    let s = parts[2]
        .parse::<u64>()
        .map_err(|_| AssError::InvalidTimestamp)?;
    let f = parts[3]
        .parse::<u64>()
        .map_err(|_| AssError::InvalidTimestamp)?;
    if m >= 60 || s >= 60 || f >= 60 {
        return Err(AssError::InvalidTimestamp);
    }
    Ok(h.saturating_mul(3_600_000)
        .saturating_add(m * 60_000)
        .saturating_add(s * 1000)
        .saturating_add((f * 1000) / 29))
}
fn scc_char(byte: u8) -> Option<char> {
    Some(match byte {
        0 => return None,
        0x2a => 'é',
        0x5c => 'é',
        0x5e => 'í',
        0x5f => 'ó',
        0x60 => 'ú',
        0x7b => 'ç',
        0x7c => '÷',
        0x7d => 'Ñ',
        0x7e => 'ñ',
        0x7f => '|',
        b' '..=b'~' => byte as char,
        _ => return None,
    })
}
fn scc_special(value: u8) -> Option<char> {
    match value {
        7 => Some('♪'),
        9 => Some('\u{00a0}'),
        0..=15 => Some('�'),
        _ => None,
    }
}
fn scc_color(value: u8) -> Rgba {
    match value {
        0 => Rgba::BLACK,
        1 => Rgba {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        },
        2 => Rgba {
            r: 0,
            g: 255,
            b: 0,
            a: 255,
        },
        3 => Rgba {
            r: 255,
            g: 255,
            b: 0,
            a: 255,
        },
        4 => Rgba {
            r: 0,
            g: 0,
            b: 255,
            a: 255,
        },
        5 => Rgba {
            r: 255,
            g: 0,
            b: 255,
            a: 255,
        },
        6 => Rgba {
            r: 0,
            g: 255,
            b: 255,
            a: 255,
        },
        _ => Rgba::WHITE,
    }
}
fn scc_style(color: Rgba, italic: bool, underline: bool) -> TextStyle {
    TextStyle {
        primary: color,
        italic,
        underline,
        ..default_style()
    }
}

fn scc_append(
    cue: &mut CueBuilder,
    value: &str,
    color: Rgba,
    italic: bool,
    underline: bool,
) -> Result<(), AssError> {
    cue.append(value, scc_style(color, italic, underline))
}

/// Decode Scenarist Closed Caption channel 1 using the original pop-on,
/// paint-on and roll-up control semantics. Unsupported positioning is ignored,
/// while text, line breaks and basic color/emphasis survive as runs.
pub fn parse_scc_track(input: &[u8], timeline: Timeline) -> Result<AssTrack, AssError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(AssError::InputTooLarge);
    }
    let text = std::str::from_utf8(input.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(input))
        .map_err(|_| AssError::InvalidUtf8)?;
    let mut lines = text.lines();
    if !lines
        .next()
        .is_some_and(|line| line.trim().eq_ignore_ascii_case("Scenarist_SCC V1.0"))
    {
        return Err(AssError::InvalidHeader);
    }
    let mut owner = Builder::new(timeline);
    let mut buffer = CueBuilder::new();
    let mut screen = CueBuilder::new();
    let mut screen_start = None;
    let mut buffered = true;
    let mut channel1 = false;
    let mut italic = false;
    let mut underline = false;
    let mut color = Rgba::WHITE;
    let mut last_time = 0;
    let mut line_count = 0usize;
    let flush_screen = |owner: &mut Builder,
                        screen: &mut CueBuilder,
                        start: &mut Option<u64>,
                        end: u64|
     -> Result<(), AssError> {
        if let Some(start) = start.take() {
            let cue = std::mem::take(screen);
            owner.push(
                start,
                end.max(start.saturating_add(1)),
                cue,
                default_layout(),
            )?;
        }
        Ok(())
    };
    for line in lines {
        line_count += 1;
        if line_count > 100_000 {
            return Err(AssError::MemoryLimit);
        }
        let mut fields = line.trim().split_whitespace();
        let Some(timestamp) = fields.next() else {
            continue;
        };
        let time = scc_time(timestamp)?;
        last_time = last_time.max(time);
        let words: Vec<u16> = fields
            .map(|word| u16::from_str_radix(word, 16).map_err(|_| AssError::InvalidCue))
            .collect::<Result<_, _>>()?;
        if words.len() > 4096 {
            return Err(AssError::MemoryLimit);
        }
        let mut index = 0;
        while index < words.len() {
            let word = words[index] & 0x7f7f;
            if (word & 0x6000) != 0 {
                if channel1 {
                    if let Some(value) = scc_char((word >> 8) as u8) {
                        scc_append(
                            if buffered { &mut buffer } else { &mut screen },
                            &value.to_string(),
                            color,
                            italic,
                            underline,
                        )?;
                    }
                    if let Some(value) = scc_char(word as u8) {
                        scc_append(
                            if buffered { &mut buffer } else { &mut screen },
                            &value.to_string(),
                            color,
                            italic,
                            underline,
                        )?;
                    }
                }
                index += 1;
                continue;
            }
            if index + 1 < words.len() && words[index + 1] & 0x7f7f == word {
                index += 1;
            }
            if (word & 0x1670) == 0x1420 {
                channel1 = word & 0x0100 == 0;
                if channel1 {
                    match word & 0x000f {
                        0 => {
                            buffered = true;
                            buffer = CueBuilder::new();
                        }
                        5..=7 => {
                            flush_screen(&mut owner, &mut screen, &mut screen_start, time)?;
                            screen_start = Some(time);
                            screen = CueBuilder::new();
                            buffered = false;
                        }
                        9 => {
                            flush_screen(&mut owner, &mut screen, &mut screen_start, time)?;
                            screen_start = Some(time);
                            screen = CueBuilder::new();
                            buffered = false;
                        }
                        12 => {
                            flush_screen(&mut owner, &mut screen, &mut screen_start, time)?;
                            screen = CueBuilder::new();
                        }
                        14 => {
                            buffer = CueBuilder::new();
                        }
                        15 => {
                            screen = std::mem::take(&mut buffer);
                            screen_start = Some(time);
                        }
                        _ => {}
                    }
                }
                index += 1;
                continue;
            }
            if channel1 {
                let target = if buffered { &mut buffer } else { &mut screen };
                if (word & 0x1040) == 0x1040 {
                    if !target.is_empty() {
                        scc_append(target, "\n", color, italic, underline)?;
                    }
                    underline = word & 1 != 0;
                    let code = ((word & 0x000e) >> 1) as u8;
                    if word & 0x0010 == 0 {
                        color = scc_color(code);
                        italic = code == 7;
                    }
                } else if (word & 0x1770) == 0x1120 {
                    underline = word & 1 != 0;
                    let code = ((word & 0x000e) >> 1) as u8;
                    color = scc_color(code);
                    italic = code == 7;
                } else if (word & 0x1770) == 0x1130 {
                    if let Some(value) = scc_special((word & 0xf) as u8) {
                        scc_append(target, &value.to_string(), color, italic, underline)?;
                    }
                }
            }
            index += 1;
        }
    }
    if let Some(start) = screen_start {
        let end = last_time
            .saturating_add(1000)
            .max(start.saturating_add(1000));
        flush_screen(&mut owner, &mut screen, &mut screen_start, end)?;
    }
    owner.finish()
}

struct StlPending {
    start: u64,
    end: u64,
    builder: CueBuilder,
    alignment: u8,
    color: Rgba,
    italic: bool,
    underline: bool,
}
fn stl_style(pending: &StlPending) -> TextStyle {
    scc_style(pending.color, pending.italic, pending.underline)
}
fn stl_digits(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn stl_push(owner: &mut Builder, pending: StlPending) -> Result<(), AssError> {
    let StlPending {
        start,
        end,
        builder,
        alignment,
        ..
    } = pending;
    owner.push(
        start,
        end,
        builder,
        Layout {
            alignment: alignment.clamp(1, 3),
            ..default_layout()
        },
    )
}

/// Parse EBU STL GSI/TTI blocks into the same bounded structured track. The
/// legacy importer is Latin-oriented; unknown control bytes are discarded, and
/// continuation blocks are joined before one indexed cue is retained.
pub fn parse_stl_track(input: &[u8], timeline: Timeline) -> Result<AssTrack, AssError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(AssError::InputTooLarge);
    }
    if input.len() < 1024 {
        return Err(AssError::InvalidHeader);
    }
    let blocks = stl_digits(&input[238..243]).ok_or(AssError::InvalidHeader)? as usize;
    if blocks == 0
        || blocks > MAX_CUES.saturating_mul(4)
        || 1024usize.saturating_add(blocks.saturating_mul(128)) > input.len()
    {
        return Err(AssError::InvalidHeader);
    }
    let fps = stl_digits(&input[6..8])
        .filter(|fps| (1..=120).contains(fps))
        .unwrap_or(25);
    let mut owner = Builder::new(timeline);
    let mut pending: Option<StlPending> = None;
    let mut additional = false;
    for number in 0..blocks {
        let block = &input[1024 + number * 128..1024 + (number + 1) * 128];
        if !additional {
            if let Some(old) = pending.take() {
                stl_push(&mut owner, old)?;
            }
            let start = stl_time(&block[5..9], fps)?;
            let end = stl_time(&block[9..13], fps)?;
            if start >= end {
                return Err(AssError::InvalidTimestamp);
            }
            pending = Some(StlPending {
                start,
                end,
                builder: CueBuilder::new(),
                alignment: block[14],
                color: Rgba::WHITE,
                italic: false,
                underline: false,
            });
        }
        let pending_ref = pending.as_mut().ok_or(AssError::InvalidCue)?;
        let mut position = 16;
        while position < 128 {
            let byte = block[position];
            position += 1;
            match byte {
                0x8a => {
                    let style = stl_style(pending_ref);
                    pending_ref.builder.append("\n", style)?;
                }
                0x80 => pending_ref.italic = true,
                0x81 => pending_ref.italic = false,
                0x82 => pending_ref.underline = true,
                0x83 => pending_ref.underline = false,
                0x8f => break,
                0..=7 => pending_ref.color = scc_color(byte),
                0x20..=0x7e => {
                    let style = stl_style(pending_ref);
                    let value = (byte as char).to_string();
                    pending_ref.builder.append(&value, style)?;
                }
                _ => {}
            }
        }
        additional = block[3] != 0xff;
        if !additional {
            let old = pending.take().ok_or(AssError::InvalidCue)?;
            stl_push(&mut owner, old)?;
        }
    }
    if let Some(old) = pending.take() {
        stl_push(&mut owner, old)?;
    }
    owner.finish()
}
fn stl_time(bytes: &[u8], fps: u64) -> Result<u64, AssError> {
    if bytes.len() != 4 {
        return Err(AssError::InvalidTimestamp);
    }
    let h = u64::from(bytes[0]);
    let m = u64::from(bytes[1]);
    let s = u64::from(bytes[2]);
    let f = u64::from(bytes[3]);
    if m >= 60 || s >= 60 || f >= fps {
        return Err(AssError::InvalidTimestamp);
    }
    Ok(h.saturating_mul(3_600_000)
        .saturating_add(m * 60_000)
        .saturating_add(s * 1000)
        .saturating_add(f * 1000 / fps.max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structured_runs_merge_and_keep_literal_markup_and_unicode_offsets() {
        let mut owner = Builder::new(Timeline::new(7, -500));
        let mut style = default_style();
        style.font = Some(owner.font("Sans").unwrap());
        assert_eq!(style.font, Some(owner.font("Sans").unwrap()));
        let mut cue = CueBuilder::new();
        cue.append("{\\i1}<b>", style).unwrap();
        cue.append("中😀", style).unwrap();
        style.italic = true;
        cue.append("\n字", style).unwrap();
        owner.push(0, 2000, cue, default_layout()).unwrap();
        let track = owner.finish().unwrap();
        let dto = track.render(0, 7).unwrap().unwrap();
        assert_eq!(dto.text, "{\\i1}<b>中😀\n字");
        assert_eq!(dto.runs.len(), 2);
        assert_eq!(dto.runs[0].end_utf16, 11);
        assert_eq!(dto.runs[0].end_byte, 15);
        assert!(dto.runs[1].style.italic);
        assert!(track.render(0, 8).is_err());
        let mut selected = Vec::new();
        track.select_into(0, 7, &mut selected).unwrap();
        assert_eq!(selected, vec![0]);
        track.select_into(1500, 7, &mut selected).unwrap();
        assert!(selected.is_empty());
    }
    #[test]
    fn ttml_preserves_nested_text_style_and_clock_or_duration_times() {
        let input = "<tt xmlns=\"http://www.w3.org/ns/ttml\" xmlns:tts=\"http://www.w3.org/ns/ttml#styling\" ttp:frameRate=\"25\"><head><styling><style xml:id=\"base\" tts:color=\"#00ff00\" tts:fontWeight=\"bold\"/></styling></head><body><p begin=\"1s\" dur=\"2s\" style=\"base\">hi <span tts:fontStyle=\"italic\">😀</span><br/>ok</p></body></tt>".as_bytes();
        let track = parse_ttml_track(input, Timeline::default()).unwrap();
        let cue = track.render(0, 0).unwrap().unwrap();
        assert_eq!(cue.start_ms, 1000);
        assert_eq!(cue.end_ms, 3000);
        assert_eq!(cue.text, "hi 😀\nok");
        assert!(cue.runs.len() >= 3);
        assert!(cue.runs[0].style.bold);
        assert!(
            cue.runs[0].style.primary
                == Rgba {
                    r: 0,
                    g: 255,
                    b: 0,
                    a: 255
                }
        );
        assert!(cue.runs.iter().any(|run| run.style.italic));
    }

    #[test]
    fn scc_pop_on_caption_decodes_channel_one_and_closes_on_erase() {
        let input =
            b"Scenarist_SCC V1.0\n00:00:00:00\t9420 9420 c1c2 94af 94af\n00:00:02:00\t942c 942c\n";
        let track = parse_scc_track(input, Timeline::default()).unwrap();
        let cue = track.render(0, 0).unwrap().unwrap();
        assert_eq!(cue.text, "AB");
        assert_eq!((cue.start_ms, cue.end_ms), (0, 2000));
    }

    #[test]
    fn stl_reads_gsi_and_one_latin_tti_block_with_frame_times() {
        let mut input = vec![b' '; 1024 + 128];
        input[6..8].copy_from_slice(b"25");
        input[12..14].copy_from_slice(b"00");
        input[238..243].copy_from_slice(b"00001");
        let block = &mut input[1024..];
        block[3] = 0xff;
        block[5..9].copy_from_slice(&[0, 0, 0, 0]);
        block[9..13].copy_from_slice(&[0, 0, 2, 0]);
        block[14] = 2;
        block[16..21].copy_from_slice(b"Hello");
        block[21] = 0x8f;
        let track = parse_stl_track(&input, Timeline::default()).unwrap();
        let cue = track.render(0, 0).unwrap().unwrap();
        assert_eq!(cue.text, "Hello");
        assert_eq!((cue.start_ms, cue.end_ms), (0, 2000));
    }

    #[test]
    fn builders_reject_limits_invalid_metrics_and_empty_documents() {
        let mut cue = CueBuilder::new();
        assert!(cue
            .append(&"a".repeat(MAX_CUE_BYTES + 1), default_style())
            .is_err());
        assert!(cue.append("\0", default_style()).is_err());
        assert!(Builder::new(Timeline::default()).finish().is_err());
        let mut owner = Builder::new(Timeline::default());
        assert!(owner.font(&"f".repeat(MAX_FONT_BYTES + 1)).is_err());
        assert!(owner.resolution(0, 720).is_err());
        let mut cue = CueBuilder::new();
        cue.append(
            "a",
            TextStyle {
                font_size: Some(f32::NAN),
                ..default_style()
            },
        )
        .unwrap();
        assert!(owner.push(0, 1000, cue, default_layout()).is_err());
        let mut cue = CueBuilder::new();
        for i in 0..=MAX_CUE_RUNS {
            let result = cue.append(
                "a",
                TextStyle {
                    italic: i % 2 == 0,
                    ..default_style()
                },
            );
            assert_eq!(result.is_err(), i == MAX_CUE_RUNS);
        }
    }
}
