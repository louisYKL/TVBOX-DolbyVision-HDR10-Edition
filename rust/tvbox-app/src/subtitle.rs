//! External subtitle ownership. Parse once on a service worker; selection and
//! bitmap decoding belong to the render owner. A cloned handle shares a document,
//! not cloned strings/bitmaps, and only one render borrower can mutate it at once.

use std::sync::{Arc, Mutex};
use tvbox_subtitle::{
    ass::{
        styled::{parse_scc_track, parse_stl_track, parse_ttml_track},
        AssTrack,
    },
    SubtitleFormat, TextTrack, Timeline,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Srt,
    Vtt,
    Ass,
    Pgs,
    Ttml,
    Scc,
    Stl,
}
impl Format {
    pub fn infer(uri: &str) -> Option<Self> {
        let path = uri.split(['?', '#']).next()?.to_ascii_lowercase();
        if path.ends_with(".srt") {
            Some(Self::Srt)
        } else if path.ends_with(".vtt") {
            Some(Self::Vtt)
        } else if path.ends_with(".ass") || path.ends_with(".ssa") {
            Some(Self::Ass)
        } else if path.ends_with(".sup") {
            Some(Self::Pgs)
        } else if path.ends_with(".ttml") {
            Some(Self::Ttml)
        } else if path.ends_with(".scc") {
            Some(Self::Scc)
        } else if path.ends_with(".stl") {
            Some(Self::Stl)
        } else {
            None
        }
    }
}
pub enum Track {
    Text(TextTrack),
    Ass(AssTrack),
    Pgs(tvbox_subtitle::pgs::Track),
}
impl Track {
    pub fn empty_text() -> Result<Self, String> {
        Ok(Self::Text(
            TextTrack::new(tvbox_subtitle::Subtitle {
                cues: Vec::new(),
                arena: tvbox_subtitle::StringArena::new(tvbox_subtitle::MAX_INPUT_BYTES),
                timeline: Timeline::default(),
            })
            .map_err(|error| error.to_string())?,
        ))
    }
    pub fn load(bytes: &[u8], format: Format) -> Result<Self, String> {
        let timeline = Timeline::default();
        match format {
            Format::Srt => TextTrack::load(bytes, SubtitleFormat::Srt, timeline)
                .map(Self::Text)
                .map_err(|error| error.to_string()),
            Format::Vtt => TextTrack::load(bytes, SubtitleFormat::Vtt, timeline)
                .map(Self::Text)
                .map_err(|error| error.to_string()),
            Format::Ass => AssTrack::load(bytes, timeline)
                .map(Self::Ass)
                .map_err(|error| error.to_string()),
            Format::Pgs => tvbox_subtitle::pgs::Track::load(bytes, timeline)
                .map(Self::Pgs)
                .map_err(|error| error.to_string()),
            Format::Ttml => parse_ttml_track(bytes, timeline)
                .map(Self::Ass)
                .map_err(|error| error.to_string()),
            Format::Scc => parse_scc_track(bytes, timeline)
                .map(Self::Ass)
                .map_err(|error| error.to_string()),
            Format::Stl => parse_stl_track(bytes, timeline)
                .map(Self::Ass)
                .map_err(|error| error.to_string()),
        }
    }
    pub fn set_timeline(&mut self, timeline: Timeline) {
        match self {
            Self::Text(track) => track.set_timeline(timeline),
            Self::Ass(track) => track.set_timeline(timeline),
            Self::Pgs(track) => track.set_timeline(timeline),
        }
    }
    pub fn select_into(
        &self,
        position_ms: u64,
        generation: u64,
        selection: &mut Vec<usize>,
    ) -> Result<(), String> {
        match self {
            Self::Text(track) => track
                .select_into(position_ms, generation, selection)
                .map_err(|error| error.to_string()),
            Self::Ass(track) => track
                .select_into(position_ms, generation, selection)
                .map_err(|error| error.to_string()),
            Self::Pgs(track) => track
                .select_into(position_ms, generation, selection)
                .map_err(|error| error.to_string()),
        }
    }
    pub fn storage_bytes(&self) -> usize {
        match self {
            Self::Text(track) => {
                track.subtitle().arena.storage_bytes()
                    + track.subtitle().cues.capacity() * std::mem::size_of::<tvbox_subtitle::Cue>()
            }
            Self::Ass(track) => track.storage_bytes(),
            Self::Pgs(track) => {
                track.source_bytes()
                    + track.metadata_bytes()
                    + tvbox_subtitle::pgs::MAX_BITMAP_BYTES
            }
        }
    }

    pub fn append_text_cue(
        &mut self,
        start_ms: u64,
        end_ms: u64,
        text: &str,
    ) -> Result<(), String> {
        match self {
            Self::Text(track) => track
                .append_cue(start_ms, end_ms, text)
                .map_err(|error| error.to_string()),
            _ => Err("embedded subtitle track is not text".into()),
        }
    }
}
#[derive(Clone)]
pub struct SubtitleHandle(Arc<Mutex<Track>>);
impl std::fmt::Debug for SubtitleHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubtitleHandle(shared)")
    }
}
impl SubtitleHandle {
    pub fn new(track: Track) -> Self {
        Self(Arc::new(Mutex::new(track)))
    }
    pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, Track>> {
        self.0.try_lock().ok()
    }
    pub fn same_document(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn retained_bytes(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .storage_bytes()
    }
    pub fn append_text_cue(&self, start_ms: u64, end_ms: u64, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .append_text_cue(start_ms, end_ms, text)
    }
}
