//! Immutable render data. Business commands stay on the UI/controller owner;
//! a render job receives only bounded text and visible-card state.
use std::sync::Arc;

pub const MAX_SCENE_ITEMS: usize = 64;
pub const MAX_SCENE_TEXT_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug)]
pub struct UiCard {
    pub title: String,
    pub subtitle: String,
    pub badge: Option<String>,
    pub enabled: bool,
}
#[derive(Clone, Debug)]
pub struct UiScene {
    pub generation: u64,
    pub title: String,
    pub message: String,
    pub footer: String,
    pub items: Arc<[UiCard]>,
    pub focus_index: usize,
    pub columns: usize,
    /// Overlay renders controls/subtitles over the independently produced video,
    /// rather than painting an opaque fullscreen background.
    pub overlay: bool,
    pub controls_visible: bool,
}
impl UiScene {
    pub fn validate(&self) -> bool {
        if self.items.len() > MAX_SCENE_ITEMS || !(1..=4).contains(&self.columns) {
            return false;
        }
        let mut size = self
            .title
            .len()
            .saturating_add(self.message.len())
            .saturating_add(self.footer.len());
        for item in self.items.iter() {
            size = size
                .saturating_add(item.title.len())
                .saturating_add(item.subtitle.len())
                .saturating_add(item.badge.as_ref().map(String::len).unwrap_or(0));
        }
        size <= MAX_SCENE_TEXT_BYTES
            && (self.items.is_empty() || self.focus_index < self.items.len())
    }
    pub fn notice(generation: u64, title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            generation,
            title: title.into(),
            message: message.into(),
            footer: String::new(),
            items: Arc::from([]),
            focus_index: 0,
            columns: 4,
            overlay: false,
            controls_visible: true,
        }
    }
}
