//! Reusable, bounded interval lookup. All intervals are end-exclusive.
use crate::{
    Cue, Generation, ParseError, Subtitle, SubtitleFormat, Timeline, TimestampMs, MAX_CUES,
};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectError {
    StaleGeneration,
    InvalidInterval,
    CueLimitExceeded,
    ArenaFull,
}
impl fmt::Display for SelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StaleGeneration => "subtitle generation is stale",
            Self::InvalidInterval => "invalid subtitle interval",
            Self::CueLimitExceeded => "subtitle interval count limit exceeded",
            Self::ArenaFull => "subtitle text arena limit exceeded",
        })
    }
}
impl std::error::Error for SelectError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Interval {
    start: TimestampMs,
    end: TimestampMs,
    index: usize,
}

/// A start-sorted interval tree with subtree maximum end times. A seek visits
/// only relevant subtrees, rather than scanning every earlier cue when a long
/// cue overlaps many short ones. Construction is O(n log n), storage O(n).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntervalIndex {
    intervals: Vec<Interval>,
    max_end: Vec<TimestampMs>,
    leaves: usize,
}
impl IntervalIndex {
    fn from_records(mut records: Vec<Interval>) -> Result<Self, SelectError> {
        if records.len() > MAX_CUES {
            return Err(SelectError::CueLimitExceeded);
        }
        if records.iter().any(|record| record.start >= record.end) {
            return Err(SelectError::InvalidInterval);
        }
        records.sort_unstable_by_key(|record| (record.start, record.index));
        let leaves = records.len().max(1).next_power_of_two();
        let mut max_end = vec![0; leaves * 2];
        for (i, record) in records.iter().enumerate() {
            max_end[leaves + i] = record.end;
        }
        for i in (1..leaves).rev() {
            max_end[i] = max_end[i * 2].max(max_end[i * 2 + 1]);
        }
        Ok(Self {
            intervals: records,
            max_end,
            leaves,
        })
    }
    pub fn new<I>(intervals: I) -> Result<Self, SelectError>
    where
        I: IntoIterator<Item = (TimestampMs, TimestampMs)>,
    {
        let mut records = Vec::new();
        for (index, (start, end)) in intervals.into_iter().enumerate() {
            if index >= MAX_CUES {
                return Err(SelectError::CueLimitExceeded);
            }
            if start >= end {
                return Err(SelectError::InvalidInterval);
            }
            records.push(Interval { start, end, index });
        }
        Self::from_records(records)
    }
    pub fn len(&self) -> usize {
        self.intervals.len()
    }
    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
    }
    pub fn storage_bytes(&self) -> usize {
        self.intervals.capacity() * std::mem::size_of::<Interval>()
            + self.max_end.capacity() * std::mem::size_of::<TimestampMs>()
    }
    fn append_sorted(
        &mut self,
        start: TimestampMs,
        end: TimestampMs,
        index: usize,
    ) -> Result<(), SelectError> {
        if start >= end {
            return Err(SelectError::InvalidInterval);
        }
        if self
            .intervals
            .last()
            .is_some_and(|record| record.start > start)
        {
            return Err(SelectError::InvalidInterval);
        }
        if self.intervals.len() == self.leaves {
            let mut all = self.intervals.clone();
            all.push(Interval { start, end, index });
            *self = Self::from_records(all)?;
            return Ok(());
        }
        let position = self.intervals.len();
        self.intervals.push(Interval { start, end, index });
        let mut node = self.leaves + position;
        self.max_end[node] = end;
        while node > 1 {
            node /= 2;
            self.max_end[node] = self.max_end[node * 2].max(self.max_end[node * 2 + 1]);
        }
        Ok(())
    }
    fn rebuild_indexed<I>(&mut self, intervals: I) -> Result<(), SelectError>
    where
        I: IntoIterator<Item = (usize, TimestampMs, TimestampMs)>,
    {
        *self = Self::from_records(
            intervals
                .into_iter()
                .map(|(index, start, end)| Interval { start, end, index })
                .collect(),
        )?;
        Ok(())
    }
    /// Clear and refill the caller's reusable buffer with original cue indices.
    /// The buffer never contains more than MAX_CUES entries; payloads are not copied.
    pub fn select_into(
        &self,
        position_ms: TimestampMs,
        timeline: Timeline,
        generation: Generation,
        output: &mut Vec<usize>,
    ) -> Result<(), SelectError> {
        output.clear();
        if generation != timeline.generation {
            return Err(SelectError::StaleGeneration);
        }
        let source = i128::from(position_ms) - i128::from(timeline.offset_ms);
        if source < 0 || source > i128::from(u64::MAX) {
            return Ok(());
        }
        self.visit(1, 0, self.leaves, source as u64, output);
        Ok(())
    }
    fn visit(&self, node: usize, left: usize, right: usize, time: u64, out: &mut Vec<usize>) {
        if left >= self.intervals.len()
            || self.max_end[node] <= time
            || self.intervals[left].start > time
        {
            return;
        }
        if right - left == 1 {
            out.push(self.intervals[left].index);
            return;
        }
        let mid = left + (right - left) / 2;
        self.visit(node * 2, left, mid, time, out);
        self.visit(node * 2 + 1, mid, right, time, out);
    }
}

/// Clip presentation endpoints at zero/u64::MAX without losing a cue that
/// straddles zero. Lookup itself uses signed i128 arithmetic, not clamped times.
pub fn presentation_times(start: u64, end: u64, timeline: Timeline) -> (u64, u64) {
    let shift =
        |t| (i128::from(t) + i128::from(timeline.offset_ms)).clamp(0, i128::from(u64::MAX)) as u64;
    (shift(start), shift(end))
}

/// Indexed SRT/WebVTT owner. The original parsing signatures and Cue fields are
/// unchanged; consume a Subtitle here when fast selection is needed.
#[derive(Debug)]
pub struct TextTrack {
    subtitle: Subtitle,
    index: IntervalIndex,
}
#[derive(Clone, Copy, Debug)]
pub struct TextCueDto<'a> {
    pub generation: Generation,
    pub start_ms: u64,
    pub end_ms: u64,
    pub cue: &'a Cue,
    /// Original payload, including existing HTML/source style markup.
    pub text: &'a str,
    pub settings: Option<&'a str>,
}
impl TextTrack {
    pub fn new(subtitle: Subtitle) -> Result<Self, SelectError> {
        if subtitle.arena.bytes_used() > crate::MAX_INPUT_BYTES
            || subtitle.arena.len() > crate::MAX_ARENA_STRINGS
            || subtitle.cues.iter().any(|cue| {
                subtitle.arena.get(cue.text).is_none()
                    || cue.id.is_some_and(|id| subtitle.arena.get(id).is_none())
                    || cue
                        .settings
                        .is_some_and(|id| subtitle.arena.get(id).is_none())
            })
        {
            return Err(SelectError::InvalidInterval);
        }
        let index = IntervalIndex::new(subtitle.cues.iter().map(|c| (c.start_ms, c.end_ms)))?;
        Ok(Self { subtitle, index })
    }
    pub fn load(
        input: &[u8],
        format: SubtitleFormat,
        timeline: Timeline,
    ) -> Result<Self, ParseError> {
        let subtitle = match format {
            SubtitleFormat::Srt => crate::parse_srt_with_timeline(input, timeline)?,
            SubtitleFormat::Vtt => crate::parse_vtt_with_timeline(input, timeline)?,
            _ => return Err(ParseError::UnsupportedFormat(format)),
        };
        Self::new(subtitle).map_err(|_| ParseError::InvalidTimestamp)
    }
    /// Append one already normalized text cue without reparsing the complete
    /// SRT document. This is used for live embedded subtitle packets.
    pub fn append_cue(
        &mut self,
        start_ms: TimestampMs,
        end_ms: TimestampMs,
        text: &str,
    ) -> Result<(), SelectError> {
        if start_ms >= end_ms {
            return Err(SelectError::InvalidInterval);
        }
        if self.subtitle.cues.len() >= crate::MAX_CUES {
            return Err(SelectError::CueLimitExceeded);
        }
        let text = self
            .subtitle
            .arena
            .intern(text)
            .map_err(|_| SelectError::ArenaFull)?;
        let index = self.subtitle.cues.len();
        self.subtitle.cues.push(Cue {
            id: None,
            start_ms,
            end_ms,
            text,
            settings: None,
        });
        if self.index.append_sorted(start_ms, end_ms, index).is_err() {
            self.index.rebuild_indexed(
                self.subtitle
                    .cues
                    .iter()
                    .enumerate()
                    .map(|(index, cue)| (index, cue.start_ms, cue.end_ms)),
            )?;
        }
        Ok(())
    }
    pub fn subtitle(&self) -> &Subtitle {
        &self.subtitle
    }
    pub fn len(&self) -> usize {
        self.subtitle.cues.len()
    }
    pub fn is_empty(&self) -> bool {
        self.subtitle.cues.is_empty()
    }
    pub fn timeline(&self) -> Timeline {
        self.subtitle.timeline
    }
    pub fn set_timeline(&mut self, timeline: Timeline) {
        self.subtitle.timeline = timeline;
    }
    pub fn select_into(
        &self,
        time: u64,
        generation: Generation,
        out: &mut Vec<usize>,
    ) -> Result<(), SelectError> {
        self.index
            .select_into(time, self.subtitle.timeline, generation, out)
    }
    pub fn render(
        &self,
        index: usize,
        generation: Generation,
    ) -> Result<Option<TextCueDto<'_>>, SelectError> {
        if generation != self.subtitle.timeline.generation {
            return Err(SelectError::StaleGeneration);
        }
        let Some(cue) = self.subtitle.cues.get(index) else {
            return Ok(None);
        };
        let (start_ms, end_ms) =
            presentation_times(cue.start_ms, cue.end_ms, self.subtitle.timeline);
        Ok(Some(TextCueDto {
            generation,
            start_ms,
            end_ms,
            cue,
            text: self.subtitle.text(cue).unwrap_or(""),
            settings: self.subtitle.settings(cue),
        }))
    }
}
