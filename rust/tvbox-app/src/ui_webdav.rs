//! Original WebDAV browser semantics with bounded, UI-owned navigation. Only
//! directory URLs/focus are stacked; no directory-sized View is cloned per level.
use crate::ui_scene::WebDavScene;
use crate::webdav::{validate_mount_target, DavEntry, MAX_DAV_ENTRIES};
use std::sync::Arc;
use url::Url;

pub const VISIBLE_DAV_ENTRIES: usize = 6;
const MAX_DAV_PARENTS: usize = 64;
const MAX_DAV_MODEL_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DavMode {
    #[default]
    Browser,
    SubtitlePicker,
}
impl DavMode {
    pub fn title(self) -> &'static str {
        match self {
            Self::Browser => "WebDAV",
            Self::SubtitlePicker => "选择外挂字幕",
        }
    }
    pub(crate) fn header_count(self) -> usize {
        if self == Self::Browser {
            3
        } else {
            2
        }
    }
}

#[derive(Clone)]
pub struct DavListing {
    pub root: String,
    pub directory: String,
    pub entries: Arc<[DavEntry]>,
    pub mode: DavMode,
}
impl std::fmt::Debug for DavListing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DavListing")
            .field("mode", &self.mode)
            .field("entries", &self.entries.len())
            .field("configured", &self.configured())
            .finish_non_exhaustive()
    }
}
impl DavListing {
    pub fn unconfigured(mode: DavMode) -> Self {
        Self {
            root: String::new(),
            directory: String::new(),
            entries: Arc::from([]),
            mode,
        }
    }
    pub fn configured(&self) -> bool {
        !self.root.is_empty()
    }
    pub fn validate(&self) -> bool {
        if !self.configured() {
            return self.directory.is_empty() && self.entries.is_empty();
        }
        if self.root.len() > 8192
            || self.directory.len() > 8192
            || self.entries.len() > MAX_DAV_ENTRIES
            || self.retained_bytes() > MAX_DAV_MODEL_BYTES
        {
            return false;
        }
        let Ok(root) = Url::parse(&self.root) else {
            return false;
        };
        let Ok(directory) = Url::parse(&self.directory) else {
            return false;
        };
        if !matches!(root.scheme(), "http" | "https")
            || root.host_str().is_none()
            || !root.username().is_empty()
            || root.password().is_some()
            || root.query().is_some()
            || root.fragment().is_some()
            || !root.path().ends_with('/')
            || !directory.path().ends_with('/')
            || validate_mount_target(&root, &directory).is_err()
        {
            return false;
        }
        self.entries.iter().all(|entry| {
            !entry.name.is_empty()
                && entry.name.len() <= 8192
                // Control characters and replacement glyphs can corrupt the
                // card layout and are not valid display names for playback
                // titles. Reject them before the listing reaches the UI.
                && entry
                    .name
                    .chars()
                    .all(|ch| !ch.is_control() && ch != '\u{FFFD}')
                && entry.url.as_str().len() <= 8192
                && entry
                    .content_type
                    .as_ref()
                    .is_none_or(|value| {
                        value.len() <= 8192
                            && value.chars().all(|ch| !ch.is_control() && ch != '\u{FFFD}')
                    })
                && validate_mount_target(&root, &entry.url).is_ok()
                && (self.mode != DavMode::SubtitlePicker
                    || (!entry.directory && is_subtitle(&entry.name)))
        })
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        self.root
            .capacity()
            .saturating_add(self.directory.capacity())
            .saturating_add(self.entries.len() * std::mem::size_of::<DavEntry>())
            .saturating_add(
                self.entries
                    .iter()
                    .map(|entry| {
                        entry
                            .name
                            .capacity()
                            .saturating_add(entry.url.as_str().len())
                            .saturating_add(entry.content_type.as_ref().map_or(0, String::capacity))
                    })
                    .fold(0usize, usize::saturating_add),
            )
    }
}

#[derive(Clone)]
struct Location {
    directory: String,
    focus: usize,
}
#[derive(Clone)]
enum Navigation {
    Root,
    Refresh,
    Enter(Location),
    Parent(Location),
}
#[derive(Clone)]
struct Pending {
    target: String,
    navigation: Navigation,
}
#[derive(Clone)]
pub(crate) struct DavState {
    pub mode: DavMode,
    pub listing: Option<Arc<DavListing>>,
    pub focus_row: usize,
    parents: Vec<Location>,
    pending: Option<Pending>,
    initial: String,
    pub reload_after_settings: bool,
}
impl DavState {
    pub fn new(mode: DavMode, start: String) -> Option<Self> {
        if start.len() > 8192 {
            return None;
        }
        Some(Self {
            mode,
            listing: None,
            focus_row: 0,
            parents: Vec::new(),
            pending: Some(Pending {
                target: start.clone(),
                navigation: Navigation::Root,
            }),
            initial: start,
            reload_after_settings: false,
        })
    }
    pub fn configured(&self) -> bool {
        self.listing
            .as_ref()
            .is_some_and(|listing| listing.configured())
    }
    pub fn enter(&mut self, target: &str) -> bool {
        let Some(listing) = &self.listing else {
            return false;
        };
        if self.pending.is_some()
            || self.parents.len() >= MAX_DAV_PARENTS
            || self.mode != DavMode::Browser
            || target == listing.directory
            || !listing
                .entries
                .iter()
                .any(|entry| entry.directory && entry.url.as_str() == target)
        {
            return false;
        }
        self.pending = Some(Pending {
            target: target.to_owned(),
            navigation: Navigation::Enter(Location {
                directory: listing.directory.clone(),
                focus: self.focus_row,
            }),
        });
        true
    }
    pub fn parent(&mut self) -> Option<String> {
        if self.pending.is_some() {
            return None;
        }
        let location = self.parents.last()?.clone();
        let target = location.directory.clone();
        self.pending = Some(Pending {
            target: target.clone(),
            navigation: Navigation::Parent(location),
        });
        Some(target)
    }
    pub fn refresh(&mut self) -> Option<String> {
        if self.pending.is_some() {
            return None;
        }
        if self.listing.is_none() {
            self.pending = Some(Pending {
                target: self.initial.clone(),
                navigation: Navigation::Root,
            });
            return Some(self.initial.clone());
        }
        if !self.configured() {
            return None;
        }
        let target = self.listing.as_ref()?.directory.clone();
        self.pending = Some(Pending {
            target: target.clone(),
            navigation: Navigation::Refresh,
        });
        Some(target)
    }
    pub fn has_parent(&self) -> bool {
        !self.parents.is_empty()
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| matches!(pending.navigation, Navigation::Enter(_)))
    }
    pub fn can_refresh(&self) -> bool {
        self.listing
            .as_ref()
            .is_none_or(|listing| listing.configured())
    }
    pub fn reload(&mut self) -> bool {
        if !self.reload_after_settings || self.pending.is_some() {
            return false;
        }
        self.reload_after_settings = false;
        self.initial.clear();
        self.pending = Some(Pending {
            target: String::new(),
            navigation: Navigation::Root,
        });
        true
    }
    pub fn reject(&mut self) {
        self.pending = None;
    }
    pub fn apply(&mut self, listing: Arc<DavListing>) -> bool {
        if !listing.validate() || listing.mode != self.mode {
            return false;
        }
        let Some(pending) = &self.pending else {
            return false;
        };
        if !pending.target.is_empty() && pending.target != listing.directory {
            return false;
        }
        if !matches!(pending.navigation, Navigation::Root)
            && self
                .listing
                .as_ref()
                .is_none_or(|old| old.root != listing.root)
        {
            return false;
        }
        let Some(pending) = self.pending.take() else {
            return false;
        };
        match pending.navigation {
            Navigation::Root => {
                self.parents.clear();
                self.focus_row = 0;
                self.initial.clone_from(&listing.directory);
            }
            Navigation::Refresh => {}
            Navigation::Enter(previous) => {
                self.parents.push(previous);
                self.focus_row = 0;
            }
            Navigation::Parent(previous) => {
                self.parents.pop();
                self.focus_row = previous.focus;
            }
        }
        self.focus_row = self.focus_row.min(listing.entries.len().saturating_sub(1));
        self.listing = Some(listing);
        true
    }
    pub fn scene(&self, first_visible: usize) -> WebDavScene {
        let path = self
            .pending
            .as_ref()
            .map(|pending| pending.target.as_str())
            .filter(|target| !target.is_empty())
            .or_else(|| {
                self.listing
                    .as_ref()
                    .map(|listing| listing.directory.as_str())
            })
            .unwrap_or(&self.initial);
        let path = Url::parse(path)
            .map(|mut url| {
                url.set_query(None);
                url.set_fragment(None);
                url.to_string()
            })
            .unwrap_or_default();
        WebDavScene {
            path: if path.is_empty() {
                if self.listing.is_none() {
                    "正在读取 WebDAV 配置…".into()
                } else {
                    "尚未配置 WebDAV".into()
                }
            } else {
                display_value(&path)
            },
            subtitle_picker: self.mode == DavMode::SubtitlePicker,
            configured: self.configured(),
            total: self
                .listing
                .as_ref()
                .map_or(0, |listing| listing.entries.len()),
            first_visible,
        }
    }
    pub fn retained_bytes(&self) -> usize {
        self.listing
            .as_ref()
            .map_or(0, |listing| listing.retained_bytes())
            .saturating_add(self.initial.capacity())
            .saturating_add(self.parents.capacity() * std::mem::size_of::<Location>())
            .saturating_add(
                self.parents
                    .iter()
                    .map(|location| location.directory.capacity())
                    .sum::<usize>(),
            )
            .saturating_add(self.pending.as_ref().map_or(0, |pending| {
                pending.target.capacity()
                    + match &pending.navigation {
                        Navigation::Enter(location) | Navigation::Parent(location) => {
                            location.directory.capacity()
                        }
                        _ => 0,
                    }
            }))
    }
}

pub fn is_video(name: &str) -> bool {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    [
        "mkv", "mp4", "m4v", "mov", "avi", "wmv", "flv", "ts", "m2ts", "mpg", "mpeg", "webm",
        "m3u8", "mpd",
    ]
    .iter()
    .any(|value| extension.eq_ignore_ascii_case(value))
}
pub fn is_subtitle(name: &str) -> bool {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    ["srt", "ass", "ssa", "scc", "stl", "ttml", "vtt"]
        .iter()
        .any(|value| extension.eq_ignore_ascii_case(value))
}
fn stem(name: &str) -> &str {
    name.rfind('.')
        .filter(|index| *index > 0)
        .map_or(name, |index| &name[..index])
}
pub fn sibling_subtitle<'a>(entries: &'a [DavEntry], video: &DavEntry) -> Option<&'a DavEntry> {
    let video_stem = stem(&video.name);
    for extension in ["srt", "ass", "ssa", "vtt", "ttml", "scc", "stl"] {
        if let Some(entry) = entries.iter().find(|entry| {
            !entry.directory
                && entry
                    .name
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(extension))
                && video_stem
                    .chars()
                    .flat_map(char::to_lowercase)
                    .eq(stem(&entry.name).chars().flat_map(char::to_lowercase))
        }) {
            return Some(entry);
        }
    }
    None
}
pub fn parent_directory(file: &str) -> Option<String> {
    let mut url = Url::parse(file).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path();
    let end = path.rfind('/')? + 1;
    let parent = path[..end].to_owned();
    url.set_path(&parent);
    Some(url.to_string())
}
pub(crate) fn display_value(value: &str) -> String {
    let count = value.chars().filter(|c| !c.is_control()).count();
    let chars = || value.chars().filter(|c| !c.is_control());
    if count <= 160 {
        return chars().collect();
    }
    chars()
        .take(72)
        .chain(std::iter::once('…'))
        .chain(chars().skip(count - 87))
        .collect()
}
pub(crate) fn size_label(bytes: Option<u64>) -> String {
    let mut size = bytes.unwrap_or(0) as f64;
    let units = ["B", "kB", "MB", "GB", "TB", "PB", "EB"];
    let mut unit = 0;
    while size >= 1000.0 && unit + 1 < units.len() {
        size /= 1000.0;
        unit += 1;
    }
    if unit == 0 || size >= 100.0 {
        format!("{size:.0} {}", units[unit])
    } else {
        format!("{size:.1} {}", units[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(name: &str) -> DavEntry {
        DavEntry {
            name: name.into(),
            url: Url::parse("https://example.test/dav/file").unwrap(),
            directory: false,
            size: None,
            content_type: None,
        }
    }
    #[test]
    fn extension_gate_and_original_sidecar_priority_are_not_content_type_guesses() {
        for name in [
            "MOVIE.MKV",
            "movie.mp4",
            "movie.m3u8",
            "movie.mpd",
            "movie.m2ts",
        ] {
            assert!(is_video(name));
        }
        for name in [
            "movie.mp4.txt",
            "movie.mp4?download=1",
            "movie",
            "movie.srt",
        ] {
            assert!(!is_video(name));
        }
        for name in ["track.SRT", "track.ttml", "track.scc", "track.stl"] {
            assert!(is_subtitle(name));
        }
        assert!(!is_subtitle("track.sup"));
        let video = entry("Épisode.MKV");
        let entries = [
            entry("épisode.ass"),
            entry("épisode.vtt"),
            entry("épisode.SRT"),
            entry("other.srt"),
        ];
        assert_eq!(
            sibling_subtitle(&entries, &video).unwrap().name,
            "épisode.SRT"
        );
        assert!(sibling_subtitle(&entries, &entry("unrelated.mkv")).is_none());
    }
    #[test]
    fn parent_and_render_projection_preserve_encoding_without_token_diagnostics() {
        assert_eq!(
            parent_directory("https://example.test/dav/films/movie%20one.mkv?token=private#x")
                .unwrap(),
            "https://example.test/dav/films/"
        );
        assert!(parent_directory("https://user:private@example.test/dav/file").is_none());
        let value = format!("https://example.test/{}end", "电影".repeat(200));
        let rendered = display_value(&value);
        assert_eq!(rendered.chars().count(), 160);
        assert!(rendered.starts_with("https://example.test/") && rendered.ends_with("end"));
        assert_eq!(display_value("a\nb\0c"), "abc");
        assert_eq!(size_label(Some(1500)), "1.5 kB");
    }
    #[test]
    fn listing_rejects_mount_escape_and_picker_directories_and_redacts_debug() {
        let mut listing = DavListing {
            root: "https://example.test/dav/".into(),
            directory: "https://example.test/dav/".into(),
            entries: Arc::from([entry("fixture.srt")]),
            mode: DavMode::Browser,
        };
        assert!(listing.validate());
        assert!(!format!("{listing:?}").contains("example.test"));
        Arc::make_mut(&mut listing.entries)[0].url =
            Url::parse("https://example.test/outside/file").unwrap();
        assert!(!listing.validate());
        listing.entries = Arc::from([entry("fixture.srt")]);
        listing.mode = DavMode::SubtitlePicker;
        assert!(listing.validate());
        Arc::make_mut(&mut listing.entries)[0].directory = true;
        assert!(!listing.validate());
        assert!(DavListing::unconfigured(DavMode::Browser).validate());
    }
}
