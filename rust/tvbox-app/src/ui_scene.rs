//! Immutable, bounded render data. Layout roles reproduce the original Android
//! screens; business actions and navigation remain on the controller owner.
use crate::poster::{DecodedPoster, MAX_POSTER_PIXELS_BYTES};
use std::sync::Arc;

pub const MAX_SCENE_ITEMS: usize = 64;
pub const MAX_SCENE_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_SCENE_POSTER_BYTES: usize = 24 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum CardStyle {
    #[default]
    GlassButton,
    HeaderAction,
    HomeAction,
    Tab,
    /// Provider category filter option shown in the home top rail. The
    /// legacy app uses a dialog, but it must never enter the poster waterfall.
    FilterAction,
    Poster,
    DetailAction,
    Episode,
    EpisodeGroup,
    SettingTile,
    SettingCategory,
    KeyCap,
    SearchSource,
    SearchInput,
    SearchAction,
    SearchWord,
    LiveChannel,
    LiveGroup,
    PlayerControl,
    FormField,
    FormConfirm,
    FormToolbar,
    FormHistory,
    AddressHistoryValue,
    AddressHistoryDelete,
    AddressHistoryClose,
    DavBack,
    DavSettings,
    DavRefresh,
    DavEntry,
}
#[derive(Clone, Debug)]
pub struct UiCard {
    pub title: String,
    pub subtitle: String,
    pub badge: Option<String>,
    pub enabled: bool,
    pub poster_url: Option<String>,
    pub poster: Option<DecodedPoster>,
    pub style: CardStyle,
}
impl UiCard {
    pub fn glass(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            badge: None,
            enabled: true,
            poster_url: None,
            poster: None,
            style: CardStyle::GlassButton,
        }
    }
    pub fn styled(mut self, style: CardStyle) -> Self {
        self.style = style;
        self
    }
    pub fn text_bytes(&self) -> usize {
        self.title
            .len()
            .saturating_add(self.subtitle.len())
            .saturating_add(self.badge.as_ref().map_or(0, String::len))
            .saturating_add(self.poster_url.as_ref().map_or(0, String::len))
    }
}
#[derive(Clone, Debug, Default)]
pub struct DetailHeader {
    pub poster_url: Option<String>,
    pub poster: Option<DecodedPoster>,
    pub site: String,
    pub year: String,
    pub area: String,
    pub language: String,
    pub genre: String,
    pub director: String,
    pub actor: String,
    pub desc: String,
    pub flags: Vec<String>,
    pub active_flag: usize,
    pub group_labels: Vec<String>,
    pub active_group: usize,
    pub reversed: bool,
    pub favorited: bool,
    pub preview_enabled: bool,
    /// Episode index restored from the legacy history record. It remains
    /// available while the detail page creates its initial preview, then the
    /// activity clears it before interactive navigation begins.
    pub resume_episode: Option<usize>,
}
#[derive(Clone, Debug, Default)]
pub struct PlayerHud {
    pub episode_title: String,
    pub hdr_badge: String,
    pub resolution_badge: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub speed_label: String,
    pub aspect_label: String,
    pub subtitle_label: String,
    pub paused: bool,
    /// Whether the legacy screen display OSD is visible.
    pub screen_display: bool,
}
#[derive(Clone, Debug)]
pub struct FormField {
    pub label: String,
    pub hint: String,
    /// Render-only tail/mask, never the full password or a persistence source.
    pub value: String,
    pub masked: bool,
}
#[derive(Clone, Debug)]
pub struct FormScene {
    pub kind: crate::ui_form::FormKind,
    pub fields: Vec<FormField>,
    pub active_field: usize,
    pub editing: bool,
    pub remote_address: String,
}
impl FormScene {
    fn text_bytes(&self) -> usize {
        self.fields
            .iter()
            .map(|field| {
                field
                    .label
                    .len()
                    .saturating_add(field.hint.len())
                    .saturating_add(field.value.len())
            })
            .fold(self.remote_address.len(), usize::saturating_add)
    }
    fn validate(&self) -> bool {
        self.fields.len() == self.kind.fields().len()
            && self.active_field < self.fields.len()
            && self.fields.iter().enumerate().all(|(index, field)| {
                field.value.chars().count() <= 160
                    && field.masked == (self.kind == crate::ui_form::FormKind::WebDav && index == 2)
                    && (!field.masked || field.value.chars().all(|c| c == '•'))
            })
    }
}
#[derive(Clone, Debug)]
pub struct AddressHistoryScene {
    pub kind: crate::ui::InputKind,
    pub values: Vec<String>,
    pub selected: usize,
}
impl AddressHistoryScene {
    fn validate(&self) -> bool {
        crate::ui_address_history::valid_kind(self.kind)
            && !self.values.is_empty()
            && self.values.len() <= crate::ui_address_history::MAX_ADDRESS_HISTORY
            && self.selected < self.values.len()
            && self.values.iter().all(|value| value.chars().count() <= 160)
    }
}
#[derive(Clone, Debug, Default)]
pub struct WebDavScene {
    /// Bounded display URL with query/fragment removed, never a request source.
    pub path: String,
    pub subtitle_picker: bool,
    pub configured: bool,
    pub total: usize,
    pub first_visible: usize,
}
impl WebDavScene {
    fn validate(&self) -> bool {
        self.path.chars().count() <= 160
            && self.total <= crate::webdav::MAX_DAV_ENTRIES
            && (self.total > 0 || self.first_visible == 0)
            && (self.total == 0 || self.first_visible < self.total)
            && self.first_visible % crate::ui_webdav::VISIBLE_DAV_ENTRIES == 0
    }
}
#[derive(Clone, Debug, Default)]
pub enum SceneKind {
    Home {
        tabs: Vec<String>,
        active_tab: usize,
        source_name: String,
        clock_text: String,
        quick_count: usize,
        recommendation_grid: bool,
    },
    Detail(Box<DetailHeader>),
    Search {
        keyword: String,
        source_filter: String,
        result_start: usize,
    },
    Settings {
        categories: Vec<String>,
        active_category: usize,
        server_url: String,
    },
    Live {
        groups: Vec<String>,
        active_group: usize,
        channel_number_osd: String,
        current_channel: String,
        /// Keeps the last frame area covered while a channel switch is
        /// starting. SurfaceView capture is optional on Android, so the
        /// retained overlay remains useful even when no bitmap is available.
        snapshot_visible: bool,
        drawer_visible: bool,
        cross_group: bool,
        channel_reverse: bool,
        show_time: bool,
        show_net_speed: bool,
        connect_timeout: u64,
        player_type: u64,
        clock_text: String,
        network_speed_text: String,
    },
    Player(Box<PlayerHud>),
    Dialog {
        body: String,
        image: Option<DecodedPoster>,
    },
    AddressHistory(AddressHistoryScene),
    WebDav(WebDavScene),
    Form(FormScene),
    #[default]
    Grid,
}
fn strings_bytes(values: &[String]) -> usize {
    values
        .iter()
        .map(String::len)
        .fold(0usize, usize::saturating_add)
}
impl SceneKind {
    pub fn text_bytes(&self) -> usize {
        match self {
            Self::Home {
                tabs,
                source_name,
                clock_text,
                ..
            } => strings_bytes(tabs)
                .saturating_add(source_name.len())
                .saturating_add(clock_text.len()),
            Self::Detail(h) => strings_bytes(&h.flags)
                .saturating_add(strings_bytes(&h.group_labels))
                .saturating_add(h.poster_url.as_ref().map_or(0, String::len))
                .saturating_add(
                    [
                        &h.site,
                        &h.year,
                        &h.area,
                        &h.language,
                        &h.genre,
                        &h.director,
                        &h.actor,
                        &h.desc,
                    ]
                    .iter()
                    .map(|s| s.len())
                    .fold(0usize, usize::saturating_add),
                ),
            Self::Search {
                keyword,
                source_filter,
                ..
            } => keyword.len().saturating_add(source_filter.len()),
            Self::Settings {
                categories,
                server_url,
                ..
            } => strings_bytes(categories).saturating_add(server_url.len()),
            Self::Live {
                groups,
                channel_number_osd,
                current_channel,
                clock_text,
                network_speed_text,
                ..
            } => strings_bytes(groups)
                .saturating_add(channel_number_osd.len())
                .saturating_add(current_channel.len())
                .saturating_add(clock_text.len())
                .saturating_add(network_speed_text.len()),
            Self::Player(h) => [
                &h.episode_title,
                &h.hdr_badge,
                &h.resolution_badge,
                &h.speed_label,
                &h.aspect_label,
                &h.subtitle_label,
            ]
            .iter()
            .map(|s| s.len())
            .fold(0usize, usize::saturating_add),
            Self::Dialog { body, .. } => body.len(),
            Self::AddressHistory(history) => strings_bytes(&history.values),
            Self::WebDav(browser) => browser.path.len(),
            Self::Form(form) => form.text_bytes(),
            Self::Grid => 0,
        }
    }
    pub fn image_bytes(&self) -> usize {
        match self {
            Self::Detail(header) => header.poster.as_ref().map_or(0, |poster| poster.rgba.len()),
            Self::Dialog { image, .. } => image.as_ref().map_or(0, |poster| poster.rgba.len()),
            _ => 0,
        }
    }
    fn validate(&self) -> bool {
        fn selection(values: &[String], active: usize, max: usize) -> bool {
            values.len() <= max
                && (if values.is_empty() {
                    active == 0
                } else {
                    active < values.len()
                })
        }
        match self {
            Self::Home {
                tabs,
                active_tab,
                quick_count,
                ..
            } => selection(tabs, *active_tab, 128) && *quick_count <= 7,
            Self::Detail(h) => {
                selection(&h.flags, h.active_flag, 128)
                    && selection(&h.group_labels, h.active_group, 256)
            }
            Self::Settings {
                categories,
                active_category,
                ..
            } => selection(categories, *active_category, 32),
            Self::Live {
                groups,
                active_group,
                ..
            } => selection(groups, *active_group, 1024),
            Self::AddressHistory(history) => history.validate(),
            Self::WebDav(browser) => browser.validate(),
            Self::Form(form) => form.validate(),
            _ => true,
        }
    }
}
#[derive(Clone, Debug)]
pub struct UiScene {
    pub generation: u64,
    pub title: String,
    pub message: String,
    pub footer: String,
    pub items: Arc<[UiCard]>,
    pub focus_index: usize,
    /// Visual-only input state. Activation still belongs to the controller;
    /// cancel, navigation and lifecycle loss must not turn this into a click.
    pub pressed_index: Option<usize>,
    pub columns: usize,
    /// Only an independently produced video makes the child layer transparent.
    pub overlay: bool,
    pub controls_visible: bool,
    /// Optional remote wallpaper decoded by the activity poster cache.
    pub wallpaper: Option<DecodedPoster>,
    pub kind: SceneKind,
}
impl UiScene {
    pub fn validate(&self) -> bool {
        if self.items.len() > MAX_SCENE_ITEMS
            || !(1..=8).contains(&self.columns)
            || !self.kind.validate()
            || self
                .pressed_index
                .is_some_and(|index| self.items.get(index).is_none_or(|card| !card.enabled))
            || (if self.items.is_empty() {
                self.focus_index != 0
            } else {
                self.focus_index >= self.items.len()
            })
        {
            return false;
        }
        let mut text = self
            .title
            .len()
            .saturating_add(self.message.len())
            .saturating_add(self.footer.len())
            .saturating_add(self.kind.text_bytes());
        let mut pixels = 0usize;
        fn image(poster: &DecodedPoster, total: &mut usize) -> bool {
            if !poster.validate() || poster.rgba.len() > MAX_POSTER_PIXELS_BYTES {
                return false;
            }
            *total = total.saturating_add(poster.rgba.len());
            *total <= MAX_SCENE_POSTER_BYTES
        }
        for card in self.items.iter() {
            text = text.saturating_add(card.text_bytes());
            if card.poster_url.as_ref().is_some_and(|url| url.len() > 8192) {
                return false;
            }
            if let Some(poster) = &card.poster {
                if !image(poster, &mut pixels) {
                    return false;
                }
            }
        }
        if let Some(poster) = &self.wallpaper {
            if !image(poster, &mut pixels) {
                return false;
            }
        }
        if let SceneKind::Detail(h) = &self.kind {
            if h.poster_url.as_ref().is_some_and(|url| url.len() > 8192) {
                return false;
            }
            if let Some(poster) = &h.poster {
                if !image(poster, &mut pixels) {
                    return false;
                }
            }
        }
        if let SceneKind::Dialog {
            image: Some(poster),
            ..
        } = &self.kind
        {
            if !image(poster, &mut pixels) {
                return false;
            }
        }
        text <= MAX_SCENE_TEXT_BYTES
    }
    pub fn notice(generation: u64, title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            generation,
            title: title.into(),
            message: message.into(),
            footer: String::new(),
            items: Arc::from([]),
            focus_index: 0,
            pressed_index: None,
            columns: 4,
            overlay: false,
            controls_visible: true,
            wallpaper: None,
            kind: SceneKind::Grid,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pressed_state_is_bounded_and_cannot_target_disabled_or_missing_cards() {
        let mut scene = UiScene::notice(1, "输入反馈", "");
        scene.pressed_index = Some(0);
        assert!(!scene.validate());
        scene.items = Arc::from([UiCard::glass("确认", "")]);
        assert!(scene.validate());
        scene.pressed_index = Some(1);
        assert!(!scene.validate());
        scene.pressed_index = Some(0);
        Arc::make_mut(&mut scene.items)[0].enabled = false;
        assert!(!scene.validate());
        scene.pressed_index = None;
        assert!(scene.validate());
    }
    #[test]
    fn form_dto_requires_password_masks_valid_selection_and_bounded_text() {
        let mut form = crate::ui_form::FormState::new(crate::ui_form::FormConfig {
            kind: crate::ui_form::FormKind::WebDav,
            active: 2,
            values: vec![
                "https://example.test".into(),
                "user".into(),
                "fixture-private".into(),
            ],
        })
        .unwrap()
        .scene();
        let mut scene = UiScene::notice(1, "WebDAV 设置", "");
        scene.kind = SceneKind::Form(form.clone());
        assert!(scene.validate());
        assert!(!format!("{scene:?}").contains("fixture-private"));
        form.fields[2].masked = false;
        scene.kind = SceneKind::Form(form.clone());
        assert!(!scene.validate());
        form.fields[2].masked = true;
        form.fields[2].value = "unmasked".into();
        scene.kind = SceneKind::Form(form.clone());
        assert!(!scene.validate());
        form.fields[2].value = "•".repeat(161);
        scene.kind = SceneKind::Form(form.clone());
        assert!(!scene.validate());
        form.fields[2].value = "•".into();
        form.active_field = 3;
        scene.kind = SceneKind::Form(form.clone());
        assert!(!scene.validate());
        form.active_field = 2;
        form.remote_address = "x".repeat(MAX_SCENE_TEXT_BYTES);
        scene.kind = SceneKind::Form(form);
        assert!(!scene.validate());
    }
    #[test]
    fn counts_page_metadata_and_urls_in_the_scene_budget() {
        let mut scene = UiScene::notice(1, "详情", "");
        scene.kind = SceneKind::Detail(Box::new(DetailHeader {
            desc: "x".repeat(MAX_SCENE_TEXT_BYTES),
            ..Default::default()
        }));
        assert!(!scene.validate());
        scene.kind = SceneKind::Grid;
        let mut card = UiCard::glass("海报", "");
        card.poster_url = Some("x".repeat(8193));
        scene.items = Arc::from([card]);
        assert!(!scene.validate());
    }
    #[test]
    fn rejects_bad_selection_and_pixel_buffers() {
        let mut scene = UiScene::notice(1, "", "");
        scene.kind = SceneKind::Home {
            tabs: vec!["主页".into()],
            active_tab: 1,
            source_name: String::new(),
            clock_text: String::new(),
            quick_count: 7,
            recommendation_grid: false,
        };
        assert!(!scene.validate());
        scene.kind = SceneKind::Grid;
        let mut card = UiCard::glass("", "");
        card.poster = Some(DecodedPoster {
            width: 10,
            height: 10,
            rgba: Arc::from([0u8; 4]),
        });
        scene.items = Arc::from([card]);
        assert!(!scene.validate());
    }
}
