//! Rust-owned screens, navigation and generation-fenced view data. Screen roles
//! and input geometry follow the legacy application, not a replacement menu.
use crate::poster::DecodedPoster;
use crate::ui_address_history::{
    AddressHistoryConfig, AddressHistoryState, VISIBLE_ADDRESS_HISTORY,
};
use crate::ui_form::{Editor, FormConfig, FormKind, FormState};
use crate::ui_layout::{UiLayout, UiViewport};
use crate::ui_scene::{
    CardStyle, DetailHeader, PlayerHud, SceneKind, UiCard, UiScene, MAX_SCENE_ITEMS,
};
use crate::ui_webdav::{DavListing, DavMode, DavState, VISIBLE_DAV_ENTRIES};
use serde_json::Value;
use std::sync::Arc;

#[path = "ui_webdav_controller.rs"]
mod webdav_controller;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Sources,
    Catalog,
    Detail,
    Search,
    SearchSources,
    Live,
    History,
    Favorites,
    WebDav,
    Settings,
    Push,
    Description,
    RemoteSearch,
    Player,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputKind {
    SubtitleUrl,
    SubtitleSearch,
    Subscription,
    LiveUrl,
    LivePassword,
    Search,
    WebDavBase,
    WebDavUser,
    WebDavPassword,
}
#[derive(Clone, Copy, Debug)]
pub enum MediaAction {
    Pause,
    Resume,
    Toggle,
    SeekBy(i64),
    SeekTo(i64),
    /// Jump to the first decodable position of the current item.
    SeekStart,
    /// Jump to the end of the current item, leaving a small decoder-safe tail.
    SeekEnd,
    SetSpeed(u32),
    Stop,
}
#[derive(Clone)]
pub enum Action {
    Back,
    Clear,
    HomeTab(usize),
    SelectFlag(usize),
    ReverseEpisodes,
    EpisodeRange(usize),
    Description(String),
    SearchSources,
    ToggleSearchSource(String),
    RemoteSearch,
    LiveGroup(usize),
    LiveChannel {
        channel: Arc<crate::live::Channel>,
        number: usize,
    },
    SubtitleUrl(String),
    SubtitleSearch(String),
    SubtitleSearchDetail(String),
    SubtitleOffset(i64),
    SubtitleOff,
    Media(MediaAction),
    /// Restart a live stream with a bounded provider timeshift offset.
    LiveTimeshift(i64),
    LiveSetting {
        key: String,
        value: Value,
    },
    SelectTrack {
        kind: tvbox_player::session::TrackKind,
        index: usize,
    },
    Edit(InputKind),
    EditText {
        kind: InputKind,
        text: String,
    },
    LoadForm {
        kind: FormKind,
        active: usize,
        value: Option<String>,
    },
    AddressHistory(InputKind),
    SelectAddressHistory(usize),
    DeleteAddressHistory(usize),
    ApplyLiveHistory(String),
    RemoveAddressHistory {
        kind: InputKind,
        value: String,
        protected: String,
    },
    OpenForm(FormConfig),
    EditFormField(usize),
    ConfirmFormField(usize),
    CommitForm,
    EndFormInput,
    Configure {
        subscription_url: Option<String>,
        live_url: Option<String>,
    },
    WebDavConfigure {
        base: String,
        username: String,
        password: String,
    },
    Type(char),
    Erase,
    Commit,
    Subscription(String),
    LiveUrl(String),
    LivePassword(String),
    WebDavSetting {
        field: String,
        value: String,
    },
    Open(Page),
    PushClipboard,
    LoadHome(String),
    Category {
        source: String,
        id: String,
        page: u32,
        /// Provider supplied category filter values. This is kept with the
        /// navigation action so paging does not silently discard selections.
        filters: Value,
    },
    Detail {
        source: String,
        id: String,
    },
    Play {
        source: String,
        flag: String,
        id: String,
        video_id: String,
        title: Arc<str>,
        play_index: usize,
        previous_id: Option<String>,
        next_id: Option<String>,
    },
    BrowseDav(String),
    SelectDavEntry(usize),
    DavSelect {
        listing: Arc<DavListing>,
        index: usize,
    },
    DavRefresh,
    OpenDavSubtitles(String),
    DavMedia {
        url: String,
        title: String,
    },
    Search(String),
    Favorite {
        source: String,
        id: String,
        title: String,
        poster: String,
    },
    RemoveLibrary {
        favorites: bool,
        source: String,
        id: String,
    },
    ToggleLibraryDelete {
        favorites: bool,
    },
    /// Remove every entry from the current history or favorites collection.
    /// The operation is explicit and only exposed on the corresponding list
    /// screen, matching the legacy clear-all affordance.
    ClearLibrary {
        favorites: bool,
    },
    Refresh,
    Setting {
        key: String,
        value: Value,
    },
    /// Select one of the grouped settings rails. The selected category stays
    /// in the UI controller, while the runtime remains the single owner of
    /// persisted setting values.
    SettingCategory(usize),
}
impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Actions may carry credentials or URL tokens. Never derive Debug for
        // the entire payload, including when an Item/View is logged later.
        f.debug_struct("Action")
            .field("variant", &std::mem::discriminant(self))
            .finish_non_exhaustive()
    }
}
impl Action {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::Subscription(v)
            | Self::LiveUrl(v)
            | Self::LivePassword(v)
            | Self::Search(v)
            | Self::LoadHome(v)
            | Self::BrowseDav(v)
            | Self::OpenDavSubtitles(v)
            | Self::SubtitleUrl(v)
            | Self::SubtitleSearch(v)
            | Self::SubtitleSearchDetail(v)
            | Self::Description(v)
            | Self::ToggleSearchSource(v) => v.capacity(),
            Self::DavMedia { url, title } => url.capacity().saturating_add(title.capacity()),
            Self::DavSelect { listing, .. } => listing.retained_bytes(),
            Self::WebDavSetting { field, value } => {
                field.capacity().saturating_add(value.capacity())
            }
            Self::EditText { text, .. } => text.capacity(),
            Self::LoadForm { value, .. } => value.as_ref().map_or(0, String::capacity),
            Self::ApplyLiveHistory(value) => value.capacity(),
            Self::RemoveAddressHistory {
                value, protected, ..
            } => value.capacity().saturating_add(protected.capacity()),
            Self::OpenForm(config) => config.retained_bytes(),
            Self::Configure {
                subscription_url,
                live_url,
            } => subscription_url
                .as_ref()
                .map_or(0, String::capacity)
                .saturating_add(live_url.as_ref().map_or(0, String::capacity)),
            Self::WebDavConfigure {
                base,
                username,
                password,
            } => base
                .capacity()
                .saturating_add(username.capacity())
                .saturating_add(password.capacity()),
            Self::Category {
                source,
                id,
                filters,
                ..
            } => source
                .capacity()
                .saturating_add(id.capacity())
                .saturating_add(crate::footprint::json(filters)),
            Self::Detail { source, id } => source.capacity().saturating_add(id.capacity()),
            Self::Play {
                source,
                flag,
                id,
                video_id,
                title,
                play_index: _,
                previous_id,
                next_id,
            } => source
                .capacity()
                .saturating_add(flag.capacity())
                .saturating_add(id.capacity())
                .saturating_add(video_id.capacity())
                .saturating_add(title.len())
                .saturating_add(previous_id.as_ref().map_or(0, String::capacity))
                .saturating_add(next_id.as_ref().map_or(0, String::capacity)),
            Self::Favorite {
                source,
                id,
                title,
                poster,
            } => source
                .capacity()
                .saturating_add(id.capacity())
                .saturating_add(title.capacity())
                .saturating_add(poster.capacity()),
            Self::RemoveLibrary { source, id, .. } => {
                source.capacity().saturating_add(id.capacity())
            }
            Self::Setting { key, value } => {
                key.capacity().saturating_add(crate::footprint::json(value))
            }
            Self::SettingCategory(_) => 0,
            Self::LiveSetting { key, value } => {
                key.capacity().saturating_add(crate::footprint::json(value))
            }
            Self::LiveTimeshift(_) => 0,
            Self::LiveChannel { channel, .. } => channel
                .name
                .capacity()
                .saturating_add(channel.group.capacity())
                .saturating_add(
                    channel
                        .urls
                        .iter()
                        .map(String::capacity)
                        .fold(0usize, usize::saturating_add),
                )
                .saturating_add(
                    channel
                        .source_names
                        .iter()
                        .map(String::capacity)
                        .fold(0usize, usize::saturating_add),
                )
                .saturating_add(channel.logo.as_ref().map_or(0, String::capacity))
                .saturating_add(channel.epg_id.as_ref().map_or(0, String::capacity))
                .saturating_add(channel.epg_now.as_ref().map_or(0, String::capacity))
                .saturating_add(channel.password.as_ref().map_or(0, String::capacity)),
            _ => 0,
        })
    }
}
#[derive(Clone, Debug)]
pub struct Item {
    pub card: UiCard,
    pub action: Action,
}
impl Item {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.card.title.capacity())
            .saturating_add(self.card.subtitle.capacity())
            .saturating_add(self.card.badge.as_ref().map_or(0, String::capacity))
            .saturating_add(self.card.poster_url.as_ref().map_or(0, String::capacity))
            .saturating_add(self.card.poster.as_ref().map_or(0, |p| p.rgba.len()))
            .saturating_add(self.action.retained_bytes())
    }
}
fn item(title: impl Into<String>, style: CardStyle, action: Action) -> Item {
    Item {
        card: UiCard::glass(title, "").styled(style),
        action,
    }
}
#[derive(Clone, Debug)]
pub struct HomeData {
    pub source: String,
    pub name: String,
    pub wallpaper: Option<String>,
    pub categories: Vec<Item>,
    pub recommendations: Vec<Item>,
    /// HOME_REC_STYLE in the legacy UserFragment. `false` keeps the
    /// recommendation rail horizontal, `true` uses the five column grid.
    pub recommendation_grid: bool,
    /// HOME_REC=2 in the legacy UserFragment. In this mode the recommendation
    /// rail contains playback history and long press toggles delete mode.
    pub recommendation_history: bool,
}
impl HomeData {
    pub(crate) fn retained_bytes(&self) -> usize {
        self.source
            .capacity()
            .saturating_add(self.name.capacity())
            .saturating_add(self.wallpaper.as_ref().map_or(0, String::capacity))
            .saturating_add(
                self.categories
                    .iter()
                    .chain(&self.recommendations)
                    .map(Item::retained_bytes)
                    .fold(0usize, usize::saturating_add),
            )
    }
}
#[derive(Clone, Debug)]
pub struct PlayGroup {
    pub flag: String,
    pub episodes: Arc<[Item]>,
}
#[derive(Clone, Debug)]
pub struct DetailModel {
    pub source: String,
    pub id: String,
    pub title: String,
    pub header: DetailHeader,
    pub groups: Vec<PlayGroup>,
}
impl DetailModel {
    pub(crate) fn retained_bytes(&self) -> usize {
        self.source
            .capacity()
            .saturating_add(self.id.capacity())
            .saturating_add(self.title.capacity())
            .saturating_add(SceneKind::Detail(Box::new(self.header.clone())).text_bytes())
            .saturating_add(
                self.groups
                    .iter()
                    .map(|g| {
                        g.flag.capacity().saturating_add(
                            g.episodes
                                .iter()
                                .map(Item::retained_bytes)
                                .fold(0usize, usize::saturating_add),
                        )
                    })
                    .fold(0usize, usize::saturating_add),
            )
    }
    pub fn from_document(source: &str, site: &str, document: &Value) -> Result<Self, String> {
        let video = document
            .get("list")
            .and_then(Value::as_array)
            .and_then(|l| l.first())
            .ok_or("详情没有影片资料")?;
        let title = label(video, "vod_name");
        let id = text(video, "vod_id");
        let from = text(video, "vod_play_from");
        let urls = text(video, "vod_play_url");
        let flags: Vec<_> = from.split("$$$").collect();
        let mut groups = Vec::new();
        let mut total = 0usize;
        for (index, group) in urls.split("$$$").enumerate() {
            if group.is_empty() {
                continue;
            }
            if groups.len() >= 128 {
                return Err("播放线路超过界面预算".into());
            }
            let flag = flags.get(index).copied().unwrap_or("").to_owned();
            let mut episodes = Vec::new();
            for (position, line) in group.split('#').filter(|line| !line.is_empty()).enumerate() {
                total += 1;
                if total > 4096 {
                    return Err("选集数量超过界面预算".into());
                }
                let (name, url) = line
                    .split_once('$')
                    .map(|(n, u)| (n.to_owned(), u))
                    .unwrap_or_else(|| (format!("第 {} 集", position + 1), line));
                let mut entry = item(
                    display(&name),
                    CardStyle::Episode,
                    Action::Play {
                        source: source.into(),
                        flag: flag.clone(),
                        id: url.into(),
                        video_id: id.clone(),
                        title: Arc::from(title.as_str()),
                        play_index: position,
                        previous_id: None,
                        next_id: None,
                    },
                );
                entry.card.enabled = valid_id(url);
                episodes.push(entry);
            }
            for index in 0..episodes.len() {
                let previous_id =
                    index
                        .checked_sub(1)
                        .and_then(|i| episodes.get(i))
                        .and_then(|e| {
                            if let Action::Play { id, .. } = &e.action {
                                Some(id.clone())
                            } else {
                                None
                            }
                        });
                let next_id = episodes.get(index + 1).and_then(|e| {
                    if let Action::Play { id, .. } = &e.action {
                        Some(id.clone())
                    } else {
                        None
                    }
                });
                if let Action::Play {
                    previous_id: previous,
                    next_id: next,
                    ..
                } = &mut episodes[index].action
                {
                    *previous = previous_id;
                    *next = next_id;
                }
            }
            groups.push(PlayGroup {
                flag,
                episodes: episodes.into(),
            });
        }
        let desc = text(video, "vod_content");
        let desc = scraper::Html::parse_fragment(&desc)
            .root_element()
            .text()
            .flat_map(str::chars)
            .take(4096)
            .collect::<String>();
        let header = DetailHeader {
            poster_url: poster_url(video),
            site: display(site),
            year: label(video, "vod_year"),
            area: label(video, "vod_area"),
            language: label(video, "vod_lang"),
            genre: label(video, "type_name"),
            director: label(video, "vod_director"),
            actor: label(video, "vod_actor"),
            desc,
            flags: groups.iter().map(|g| display(&g.flag)).collect(),
            ..Default::default()
        };
        let model = Self {
            source: source.into(),
            id,
            title,
            header,
            groups,
        };
        if model.retained_bytes() > 8 * 1024 * 1024 {
            return Err("详情超过界面内存预算".into());
        }
        Ok(model)
    }
}
#[derive(Clone)]
struct View {
    page: Page,
    title: String,
    message: String,
    items: Arc<[Item]>,
    focus: usize,
    columns: usize,
    kind: SceneKind,
    home: Option<Arc<HomeData>>,
    detail: Option<Arc<DetailModel>>,
    live: Option<Arc<[Item]>>,
    live_index: usize,
    live_line: usize,
    address_history: Option<AddressHistoryState>,
    webdav: Option<DavState>,
    form: Option<FormState>,
    /// Full settings list retained while a category is selected. Keeping one
    /// bounded Arc lets category changes avoid refetching or duplicating the
    /// setting payload.
    settings_all: Option<Arc<[Item]>>,
    settings_category: usize,
}
impl View {
    fn new(page: Page, title: impl Into<String>, items: Vec<Item>) -> Self {
        let (columns, kind) = match page {
            Page::Home => (
                5,
                SceneKind::Home {
                    tabs: vec!["主页".into()],
                    active_tab: 0,
                    source_name: "影视仓".into(),
                    clock_text: String::new(),
                    quick_count: 7,
                    recommendation_grid: false,
                },
            ),
            Page::Detail => (6, SceneKind::Detail(Box::default())),
            Page::Search => (
                3,
                SceneKind::Search {
                    keyword: String::new(),
                    source_filter: "指定搜索源".into(),
                    result_start: 42,
                },
            ),
            Page::Settings => (
                2,
                SceneKind::Settings {
                    categories: SETTINGS_CATEGORIES
                        .iter()
                        .map(|value| (*value).into())
                        .collect(),
                    active_category: 0,
                    server_url: String::new(),
                },
            ),
            Page::Player => (8, SceneKind::Player(Box::default())),
            Page::WebDav => (1, SceneKind::WebDav(Default::default())),
            Page::Catalog | Page::History | Page::Favorites => (5, SceneKind::Grid),
            _ => (4, SceneKind::Grid),
        };
        Self {
            page,
            title: title.into(),
            message: String::new(),
            items: items.into(),
            focus: 0,
            columns,
            kind,
            home: None,
            detail: None,
            live: None,
            live_index: 0,
            live_line: 0,
            address_history: None,
            webdav: None,
            form: None,
            settings_all: None,
            settings_category: 0,
        }
    }
    fn retained_bytes(&self) -> usize {
        self.items
            .iter()
            .map(Item::retained_bytes)
            .fold(0usize, usize::saturating_add)
            .saturating_add(self.kind.text_bytes())
            .saturating_add(self.kind.image_bytes())
            .saturating_add(self.title.capacity())
            .saturating_add(self.message.capacity())
            .saturating_add(
                self.address_history
                    .as_ref()
                    .map_or(0, |history| history.config.retained_bytes()),
            )
            .saturating_add(self.webdav.as_ref().map_or(0, DavState::retained_bytes))
            .saturating_add(self.form.as_ref().map_or(0, FormState::retained_bytes))
            .saturating_add(self.home.as_ref().map_or(0, |h| h.retained_bytes()))
            .saturating_add(self.detail.as_ref().map_or(0, |d| d.retained_bytes()))
            .saturating_add(self.live.as_ref().map_or(0, |l| {
                l.iter()
                    .map(Item::retained_bytes)
                    .fold(0usize, usize::saturating_add)
            }))
            .saturating_add(self.settings_all.as_ref().map_or(0, |items| {
                items
                    .iter()
                    .map(Item::retained_bytes)
                    .fold(0usize, usize::saturating_add)
            }))
    }
}
pub struct UiController {
    current: View,
    back: Vec<View>,
    generation: u64,
    busy: bool,
    editor: Option<Editor>,
    pressed: Option<(u64, usize)>,
    wallpaper_url: Option<String>,
    live_osd_until: Option<std::time::Instant>,
    library_delete_mode: bool,
    home_history_delete_mode: bool,
}
impl Default for UiController {
    fn default() -> Self {
        Self::new()
    }
}
impl UiController {
    pub fn new() -> Self {
        let mut current = View::new(Page::Home, "影视仓", Vec::new());
        current.items = home_items(None, 0, &[]).into();
        current.focus = 2; // first quick action, after header + 主页 tab
        Self {
            current,
            back: Vec::new(),
            generation: 1,
            busy: false,
            editor: None,
            pressed: None,
            wallpaper_url: None,
            live_osd_until: None,
            library_delete_mode: false,
            home_history_delete_mode: false,
        }
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn set_wallpaper_url(&mut self, url: Option<String>) {
        let url = url.filter(|value| value.len() <= 8192);
        if self.wallpaper_url != url {
            self.wallpaper_url = url;
        }
    }
    pub fn wallpaper_url(&self) -> Option<&str> {
        self.wallpaper_url.as_deref()
    }
    pub fn page(&self) -> &Page {
        &self.current.page
    }
    pub fn toggle_library_delete(&mut self, favorites: bool) -> bool {
        if !favorites
            && self.current.page == Page::Home
            && self
                .current
                .home
                .as_ref()
                .is_some_and(|home| home.recommendation_history)
        {
            self.home_history_delete_mode = !self.home_history_delete_mode;
            return true;
        }
        let page_matches = (favorites && self.current.page == Page::Favorites)
            || (!favorites && self.current.page == Page::History);
        if !page_matches {
            return false;
        }
        self.library_delete_mode = !self.library_delete_mode;
        self.refresh_library_delete_label(favorites);
        true
    }
    fn refresh_library_delete_label(&mut self, favorites: bool) {
        let mut items = self.current.items.to_vec();
        for entry in &mut items {
            if matches!(
                entry.action,
                Action::ToggleLibraryDelete { favorites: value } if value == favorites
            ) {
                entry.card.title = if self.library_delete_mode {
                    "退出删除模式".into()
                } else {
                    "删除模式".into()
                };
                entry.card.subtitle = if self.library_delete_mode {
                    "选择条目删除，长按可退出".into()
                } else {
                    "选择条目后删除观看记录".into()
                };
            }
        }
        self.current.items = items.into();
    }
    fn library_action(&self, action: Action) -> Action {
        if self.current.page == Page::Home
            && self.home_history_delete_mode
            && self
                .current
                .home
                .as_ref()
                .is_some_and(|home| home.recommendation_history)
        {
            if let Action::Detail { source, id } = action {
                return Action::RemoveLibrary {
                    favorites: false,
                    source,
                    id,
                };
            }
        }
        if !self.library_delete_mode {
            return action;
        }
        let favorites = match self.current.page {
            Page::Favorites => true,
            Page::History => false,
            _ => return action,
        };
        match action {
            Action::Detail { source, id } => Action::RemoveLibrary {
                favorites,
                source,
                id,
            },
            action => action,
        }
    }
    pub fn has_back(&self) -> bool {
        !self.back.is_empty()
    }
    pub fn editing(&self) -> bool {
        self.editor.is_some() || self.current.form.as_ref().is_some_and(|form| form.editing)
    }
    pub fn search_keyword(&self) -> Option<&str> {
        match &self.current.kind {
            SceneKind::Search { keyword, .. } => Some(keyword.as_str()),
            _ => None,
        }
    }
    pub fn play_index_for_action(&self, index: usize) -> usize {
        let SceneKind::Detail(header) = &self.current.kind else {
            return index;
        };
        if !header.reversed {
            return index;
        }
        self.current
            .detail
            .as_ref()
            .and_then(|model| model.groups.get(header.active_flag))
            .map(|group| group.episodes.len().saturating_sub(1).saturating_sub(index))
            .unwrap_or(index)
    }
    fn advance(&mut self) {
        self.clear_press();
        self.generation = self.generation.saturating_add(1);
        self.busy = false;
    }
    pub fn open(&mut self, page: Page, title: impl Into<String>, items: Vec<Item>) -> u64 {
        // Reopening the current role is a refresh or a replacement (for
        // example selecting another title while already on the detail page).
        // Keeping a second copy of that same page makes Back walk through
        // identical screens and needlessly retains posters and result data.
        if self.current.page != page {
            while !self.back.is_empty()
                && (self.back.len() >= 16
                    || self
                        .back
                        .iter()
                        .map(View::retained_bytes)
                        .fold(self.current.retained_bytes(), usize::saturating_add)
                        > 8 * 1024 * 1024)
            {
                self.back.remove(0);
            }
            self.back.push(self.current.clone());
        }
        self.editor = None;
        self.library_delete_mode = false;
        self.current = View::new(page, title, items);
        self.advance();
        self.generation
    }
    pub fn return_home(&mut self) {
        if self.current.page == Page::Home {
            return;
        }
        if let Some(index) = self.back.iter().rposition(|v| v.page == Page::Home) {
            self.current = self.back[index].clone();
            self.back.truncate(index);
            self.editor = None;
            self.advance();
        } else {
            self.open(Page::Home, "影视仓", home_items(None, 0, &[]));
        }
    }
    pub fn pending(&mut self, message: impl Into<String>) -> u64 {
        self.sync_webdav_focus();
        self.advance();
        self.busy = true;
        self.current.message = bounded_message(message.into());
        if self.current.form.is_some() {
            self.rebuild_form();
        }
        if self.current.address_history.is_some() {
            self.rebuild_address_history();
        }
        if self.current.webdav.is_some() {
            self.rebuild_webdav();
        }
        self.generation
    }
    pub fn error(&mut self, generation: u64, message: impl Into<String>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.current.message = bounded_message(message.into());
        let was_busy = self.busy;
        self.busy = false;
        if was_busy && self.current.form.is_some() {
            self.rebuild_form();
        }
        if was_busy && self.current.address_history.is_some() {
            self.rebuild_address_history();
        }
        if was_busy && self.current.webdav.is_some() {
            if let Some(webdav) = self.current.webdav.as_mut() {
                webdav.reject();
            }
            self.rebuild_webdav();
        }
        true
    }
    pub fn replace(
        &mut self,
        generation: u64,
        items: Vec<Item>,
        message: impl Into<String>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        if items.len() > 4096
            || items
                .iter()
                .map(Item::retained_bytes)
                .fold(0usize, usize::saturating_add)
                > 8 * 1024 * 1024
        {
            return self.error(generation, "页面数据超过界面预算");
        }
        self.clear_press();
        self.current.items = items.into();
        if self.library_delete_mode {
            let favorites = self.current.page == Page::Favorites;
            if self.current.page == Page::History || favorites {
                self.refresh_library_delete_label(favorites);
            }
        }
        self.current.focus = 0;
        self.current.message = bounded_message(message.into());
        self.busy = false;
        true
    }
    pub fn show(
        &mut self,
        generation: u64,
        page: Page,
        title: String,
        mut items: Vec<Item>,
        message: String,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        self.clear_press();
        if self.current.page == Page::Home && page == Page::Catalog {
            let active = match self.current.kind {
                SceneKind::Home { active_tab, .. } => active_tab,
                _ => 0,
            };
            let all = home_items(self.current.home.as_deref(), active, &items);
            self.current.items = all.into();
            // Preserve the category rail focus when its asynchronous catalogue
            // arrives; moving focus automatically makes remote navigation jump.
            let tab = active + 1;
            self.current.focus = tab.min(self.current.items.len().saturating_sub(1));
            return self.error(generation, message);
        }
        if page == Page::Search {
            if self.current.page != Page::Search {
                self.begin_search("");
            }
            let mut controls = search_items();
            controls.append(&mut items);
            // Keep the keyword, keyboard and editor while asynchronous results
            // replace only the right-hand results pane.
            let ok = self.replace(self.generation, controls, message);
            self.sync_editor_label();
            return ok;
        }
        if page == Page::Live {
            return self.show_live(generation, items, message);
        }
        if self.current.page != page {
            self.current = View::new(page.clone(), title.clone(), Vec::new());
        }
        if page == Page::Settings {
            for entry in &mut items {
                entry.card.style = CardStyle::SettingTile;
            }
            let all: Arc<[Item]> = items.into();
            self.current.settings_all = Some(all.clone());
            self.current.settings_category = 0;
            if let SceneKind::Settings {
                active_category, ..
            } = &mut self.current.kind
            {
                *active_category = 0;
            }
            self.current.items = filter_settings_category(&all, 0).into();
            self.current.title = title;
            self.current.page = page;
            return self.replace(generation, self.current.items.to_vec(), message);
        }
        self.current.title = title;
        self.current.page = page;
        self.replace(generation, items, message)
    }

    /// Switch the visible settings group without a network round trip. The
    /// complete bounded list is retained in `settings_all` so every legacy
    /// setting remains reachable from the single legacy "通用" page.
    pub fn select_setting_category(&mut self, category: usize) -> bool {
        if self.current.page != Page::Settings || category >= SETTINGS_CATEGORIES.len() {
            return false;
        }
        let Some(all) = self.current.settings_all.clone() else {
            return false;
        };
        let items = filter_settings_category(&all, category);
        if let SceneKind::Settings {
            active_category, ..
        } = &mut self.current.kind
        {
            *active_category = category;
        }
        self.current.settings_category = category;
        self.current.items = items.into();
        self.current.focus = 0;
        self.clear_press();
        true
    }
    pub fn show_home(&mut self, generation: u64, data: HomeData, message: String) -> bool {
        if generation != self.generation {
            return false;
        }
        self.set_wallpaper_url(data.wallpaper.clone());
        self.clear_press();
        let mut tabs = vec!["主页".into()];
        tabs.extend(data.categories.iter().map(|i| i.card.title.clone()));
        let items = home_items(Some(&data), 0, &data.recommendations);
        self.current = View::new(Page::Home, "影视仓", items);
        self.home_history_delete_mode = false;
        self.current.focus = 1 + tabs.len();
        self.current.kind = SceneKind::Home {
            tabs,
            active_tab: 0,
            source_name: data.name.clone(),
            clock_text: String::new(),
            quick_count: 7,
            recommendation_grid: data.recommendation_grid,
        };
        self.current.home = Some(Arc::new(data));
        self.error(generation, message)
    }
    pub fn select_home_tab(&mut self, index: usize) -> Option<Action> {
        self.clear_press();
        let SceneKind::Home {
            tabs,
            active_tab,
            quick_count,
            ..
        } = &mut self.current.kind
        else {
            return None;
        };
        if index >= tabs.len() {
            return None;
        }
        let was_active = *active_tab;
        let has_source = self
            .current
            .home
            .as_ref()
            .is_some_and(|home| !home.source.is_empty());
        *active_tab = index;
        *quick_count = if index == 0 { 7 } else { 0 };
        let data = self.current.home.as_deref();
        let body = if index == 0 {
            data.map_or(&[][..], |h| h.recommendations.as_slice())
        } else {
            &[]
        };
        self.current.items = home_items(data, index, body).into();
        self.current.focus = index + 1;
        if index == 0 {
            // HomeActivity opens the source selector when the already active
            // "主页" rail is clicked. Selecting it while returning from a
            // category only changes the visible rail and keeps the home page.
            (was_active == 0).then(|| {
                if has_source {
                    Action::Open(Page::Sources)
                } else {
                    Action::Open(Page::Settings)
                }
            })
        } else {
            data?.categories.get(index - 1).map(|i| i.action.clone())
        }
    }
    pub fn show_detail(&mut self, generation: u64, model: DetailModel) -> bool {
        if generation != self.generation {
            return false;
        }
        self.current = View::new(Page::Detail, model.title.clone(), Vec::new());
        self.current.kind = SceneKind::Detail(Box::new(model.header.clone()));
        self.current.detail = Some(Arc::new(model));
        self.rebuild_detail();
        self.busy = false;
        true
    }

    /// Return the first playable episode for the detail page's embedded
    /// preview. The normal episode action remains unchanged, so a preview can
    /// be cancelled or promoted to the full player without duplicating data.
    pub fn preview_action(&self) -> Option<Action> {
        let model = self.current.detail.as_ref()?;
        let group = model.groups.get(model.header.active_flag)?;
        let preferred = model.header.resume_episode.unwrap_or_else(|| {
            if model.header.reversed {
                group.episodes.len().saturating_sub(1)
            } else {
                0
            }
        });
        let entries = if model.header.reversed {
            group.episodes.iter().rev().collect::<Vec<_>>()
        } else {
            group.episodes.iter().collect::<Vec<_>>()
        };
        entries
            .get(preferred.min(entries.len().saturating_sub(1)))
            .filter(|entry| entry.card.enabled)
            .or_else(|| entries.iter().find(|entry| entry.card.enabled))
            .map(|entry| entry.action.clone())
    }
    pub fn clear_resume_episode(&mut self) {
        if let SceneKind::Detail(header) = &mut self.current.kind {
            header.resume_episode = None;
        }
    }
    fn rebuild_detail(&mut self) {
        self.clear_press();
        let Some(model) = &self.current.detail else {
            return;
        };
        let SceneKind::Detail(header) = &mut self.current.kind else {
            return;
        };
        let resume_episode = header.resume_episode;
        header.active_flag = header.active_flag.min(model.groups.len().saturating_sub(1));
        let group = model.groups.get(header.active_flag);
        self.current.columns = episode_columns(group.map_or(&[][..], |g| g.episodes.as_ref()));
        let count = group.map_or(0, |g| g.episodes.len());
        let size = episode_group_size(count, self.current.columns);
        if let Some(index) = resume_episode {
            header.active_group = index.min(count.saturating_sub(1)) / size;
        }
        header.group_labels = if count > 1 {
            (0..count.div_ceil(size))
                .map(|n| {
                    let first = n * size + 1;
                    let last = ((n + 1) * size).min(count);
                    if header.reversed {
                        format!("{} - {}", count - first + 1, count - last + 1)
                    } else {
                        format!("{first} - {last}")
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        header.active_group = header
            .active_group
            .min(header.group_labels.len().saturating_sub(1));
        let preferred_episode = resume_episode
            .unwrap_or_else(|| {
                if header.reversed {
                    count.saturating_sub(1)
                } else {
                    0
                }
            })
            .min(count.saturating_sub(1));
        let first_play = group
            .and_then(|g| {
                if header.reversed {
                    g.episodes.iter().rev().nth(preferred_episode)
                } else {
                    g.episodes.get(preferred_episode)
                }
            })
            .map(|i| i.action.clone())
            .unwrap_or(Action::Back);
        let mut entries = vec![
            item("立即播放", CardStyle::DetailAction, first_play.clone()),
            item(
                "快速搜索",
                CardStyle::DetailAction,
                Action::Search(model.title.clone()),
            ),
            item(
                "简介",
                CardStyle::DetailAction,
                Action::Description(model.header.desc.clone()),
            ),
            item(
                if header.favorited {
                    "取消收藏"
                } else {
                    "加入收藏"
                },
                CardStyle::DetailAction,
                Action::Favorite {
                    source: model.source.clone(),
                    id: model.id.clone(),
                    title: model.title.clone(),
                    poster: model.header.poster_url.clone().unwrap_or_default(),
                },
            ),
        ];
        // The original detail screen keeps preview playback inside the poster
        // column. Its four action buttons remain Play, Quick Search, Summary,
        // and Favorite. Adding a fifth preview button shifts the favorite
        // action outside the fixed detailActionsRow on a 1280 design surface.
        entries[0].card.enabled = count != 0;
        for (index, flag) in header.flags.iter().enumerate() {
            let mut entry = item(flag.clone(), CardStyle::Tab, Action::SelectFlag(index));
            if index == header.active_flag {
                entry.card.badge = Some("当前线路".into());
            }
            entries.push(entry);
        }
        if count > 1 {
            entries.push(item(
                if header.reversed { "倒序" } else { "正序" },
                CardStyle::EpisodeGroup,
                Action::ReverseEpisodes,
            ));
            for (index, label) in header.group_labels.iter().enumerate() {
                let mut entry = item(
                    label.clone(),
                    CardStyle::EpisodeGroup,
                    Action::EpisodeRange(index),
                );
                if index == header.active_group {
                    entry.card.badge = Some("当前分组".into());
                }
                entries.push(entry);
            }
        }
        if let Some(group) = group {
            if header.reversed {
                entries.extend(group.episodes.iter().rev().cloned());
            } else {
                entries.extend(group.episodes.iter().cloned());
            }
        }
        self.current.items = entries.into();
        if let Some(index) = resume_episode {
            let first = self
                .current
                .items
                .iter()
                .position(|entry| entry.card.style == CardStyle::Episode);
            self.current.focus = first
                .map(|first| first + index.min(count.saturating_sub(1)))
                .unwrap_or(0)
                .min(self.current.items.len().saturating_sub(1));
        } else {
            self.current.focus = self
                .current
                .focus
                .min(self.current.items.len().saturating_sub(1));
        }
    }
    pub fn favorite_changed(
        &mut self,
        generation: u64,
        source: &str,
        id: &str,
        added: bool,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        let Some(model) = &self.current.detail else {
            return false;
        };
        if model.source != source || model.id != id {
            return false;
        }
        let SceneKind::Detail(header) = &mut self.current.kind else {
            return false;
        };
        header.favorited = added;
        self.rebuild_detail();
        self.current.message = if added {
            "已加入收藏"
        } else {
            "已取消收藏"
        }
        .into();
        self.busy = false;
        true
    }
    pub fn select_flag(&mut self, index: usize) {
        self.clear_resume_episode();
        let selected = self
            .current
            .items
            .get(self.current.focus)
            .and_then(|entry| match &entry.action {
                Action::Play { id, .. } => Some((id.clone(), entry.card.title.clone())),
                _ => None,
            });
        let SceneKind::Detail(header) = &mut self.current.kind else {
            return;
        };
        if index >= header.flags.len() {
            return;
        }
        header.active_flag = index;
        header.active_group = 0;
        self.rebuild_detail();
        if let Some((id, title)) = selected {
            if let Some(position) = self.current.items.iter().position(|entry| {
                matches!(&entry.action, Action::Play { id: candidate, .. } if candidate == &id)
                    || (entry.card.style == CardStyle::Episode && entry.card.title == title)
            }) {
                self.current.focus = position;
                return;
            }
        }
        self.current.focus = 4 + index;
    }
    pub fn reverse_episodes(&mut self) {
        self.clear_resume_episode();
        let selected = self
            .current
            .items
            .get(self.current.focus)
            .and_then(|i| match &i.action {
                Action::Play { id, .. } => Some(id.clone()),
                _ => None,
            });
        let SceneKind::Detail(header) = &mut self.current.kind else {
            return;
        };
        header.reversed = !header.reversed;
        self.rebuild_detail();
        if let Some(selected) = selected {
            if let Some(index) = self
                .current
                .items
                .iter()
                .position(|i| matches!(&i.action, Action::Play { id, .. } if id == &selected))
            {
                self.current.focus = index;
            }
        }
    }
    pub fn episode_range(&mut self, index: usize) {
        self.clear_resume_episode();
        let SceneKind::Detail(header) = &mut self.current.kind else {
            return;
        };
        if index >= header.group_labels.len() {
            return;
        }
        header.active_group = index;
        let count = self
            .current
            .items
            .iter()
            .filter(|i| i.card.style == CardStyle::Episode)
            .count();
        let size = episode_group_size(count, self.current.columns);
        let Some(first) = self
            .current
            .items
            .iter()
            .position(|i| i.card.style == CardStyle::Episode)
        else {
            return;
        };
        self.current.focus = (first + index * size).min(self.current.items.len() - 1);
    }
    pub fn set_dialog(&mut self, body: String) {
        self.set_dialog_with_image(body, None);
    }
    pub fn set_dialog_with_image(&mut self, body: String, image: Option<DecodedPoster>) {
        self.current.kind = SceneKind::Dialog {
            body: body.chars().take(8192).collect(),
            image,
        };
    }
    pub fn description(&mut self, title: &str, body: String) {
        self.open(
            Page::Description,
            title,
            vec![item("关闭", CardStyle::GlassButton, Action::Back)],
        );
        self.current.kind = SceneKind::Dialog { body, image: None };
    }
    pub fn show_address_history(&mut self, generation: u64, config: AddressHistoryConfig) -> bool {
        if generation != self.generation {
            return false;
        }
        let Some(mut history) = AddressHistoryState::new(config) else {
            return self.error(generation, "地址历史无效");
        };
        self.busy = false;
        if let Some(previous) = &self.current.address_history {
            if previous.config.kind != history.config.kind {
                return false;
            }
            history.focus_row = previous.focus_row.min(history.config.values.len() - 1);
            self.current.message = "历史地址已删除".into();
        } else {
            self.current.message.clear();
            self.end_form_input();
            // Loading history temporarily disabled the form. Restore its
            // controls before retaining it as the modal's back view.
            if self.current.form.is_some() {
                self.rebuild_form();
            }
            self.open(
                Page::Description,
                crate::ui_address_history::title(history.config.kind),
                Vec::new(),
            );
            self.current.columns = 1;
        }
        self.current.kind = SceneKind::AddressHistory(history.scene());
        self.current.address_history = Some(history);
        self.rebuild_address_history();
        true
    }
    fn rebuild_address_history(&mut self) {
        self.clear_press();
        let Some(history) = &mut self.current.address_history else {
            return;
        };
        if let Some(Item {
            action: Action::SelectAddressHistory(row) | Action::DeleteAddressHistory(row),
            ..
        }) = self.current.items.get(self.current.focus)
        {
            history.focus_row = (*row).min(history.config.values.len() - 1);
        }
        let scene = history.scene();
        let mut entries = Vec::with_capacity(history.config.values.len() * 2 + 1);
        for (index, value) in scene.values.iter().enumerate() {
            let selected = index == scene.selected;
            let mut entry = item(
                if selected {
                    format!("√ {value}")
                } else {
                    value.clone()
                },
                CardStyle::AddressHistoryValue,
                Action::SelectAddressHistory(index),
            );
            entry.card.badge = selected.then(|| "当前地址".into());
            entry.card.enabled = !self.busy;
            entries.push(entry);
            let mut delete = item(
                "删除",
                CardStyle::AddressHistoryDelete,
                Action::DeleteAddressHistory(index),
            );
            delete.card.enabled = !selected && !self.busy;
            entries.push(delete);
        }
        entries.push(item("关闭", CardStyle::AddressHistoryClose, Action::Back));
        self.current.items = entries.into();
        self.current.focus = if self.busy {
            self.current.items.len() - 1
        } else {
            history.focus_row.min(history.config.values.len() - 1) * 2
        };
    }
    pub fn select_address_history(&mut self, index: usize) -> Option<Action> {
        if self.busy {
            return None;
        }
        let history = self.current.address_history.as_ref()?;
        let value = history.value(index)?.to_owned();
        if index == history.config.selected {
            self.back();
            return None;
        }
        if history.config.kind == InputKind::LiveUrl {
            Some(Action::ApplyLiveHistory(value))
        } else {
            self.back();
            Some(Action::Configure {
                subscription_url: Some(value),
                live_url: None,
            })
        }
    }
    pub fn delete_address_history(&self, index: usize) -> Option<Action> {
        if self.busy {
            return None;
        }
        let history = self.current.address_history.as_ref()?;
        if index == history.config.selected {
            return None;
        }
        Some(Action::RemoveAddressHistory {
            kind: history.config.kind,
            value: history.value(index)?.to_owned(),
            protected: history.value(history.config.selected)?.to_owned(),
        })
    }
    pub fn live_history_applied(&mut self, generation: u64, value: String) -> bool {
        if generation != self.generation
            || !self.busy
            || !self
                .current
                .address_history
                .as_ref()
                .is_some_and(|history| history.config.kind == InputKind::LiveUrl)
        {
            return false;
        }
        let Some(history) = self.current.address_history.as_ref() else {
            return false;
        };
        if !history.config.values.contains(&value) {
            return false;
        }
        if !self.back() {
            return false;
        }
        if self.current.form.is_some() {
            self.fill_input(InputKind::LiveUrl, value);
        }
        self.error(self.generation, "直播地址已选择")
    }
    pub fn show_form(&mut self, generation: u64, config: FormConfig) -> bool {
        if generation != self.generation {
            return false;
        }
        if !config.validate() {
            return self.error(generation, "表单内容无效");
        }
        self.busy = false;
        self.current.message.clear();
        if config.kind == FormKind::WebDav {
            if let Some(state) = &mut self.current.webdav {
                state.reject();
                state.reload_after_settings = true;
                self.rebuild_webdav();
            }
        }
        self.open_form(config)
    }
    pub fn webdav_saved(&mut self, generation: u64) -> bool {
        if generation != self.generation
            || !self.busy
            || !self
                .current
                .form
                .as_ref()
                .is_some_and(|form| form.kind == FormKind::WebDav)
        {
            return false;
        }
        self.close_form();
        self.error(self.generation, "WebDAV 设置已保存")
    }
    pub fn open_form(&mut self, config: FormConfig) -> bool {
        let Some(form) = FormState::new(config) else {
            return false;
        };
        self.open(Page::Settings, form.kind.title(), Vec::new());
        self.current.form = Some(form);
        let Some(form) = self.current.form.as_ref() else {
            return false;
        };
        self.current.kind = SceneKind::Form(form.scene());
        self.current.columns = 6;
        self.rebuild_form();
        true
    }
    fn rebuild_form(&mut self) {
        self.clear_press();
        let Some(form) = &self.current.form else {
            return;
        };
        let mut entries = form
            .kind
            .fields()
            .iter()
            .enumerate()
            .map(|(index, kind)| {
                item(
                    match kind {
                        InputKind::Subscription => "点播地址",
                        InputKind::LiveUrl => "直播地址",
                        InputKind::WebDavBase => "WebDAV 地址",
                        InputKind::WebDavUser => "WebDAV 用户名",
                        InputKind::WebDavPassword => "WebDAV 密码",
                        _ => "输入字段",
                    },
                    CardStyle::FormField,
                    Action::EditFormField(index),
                )
            })
            .collect::<Vec<_>>();
        if form.kind == FormKind::Subscription {
            entries.push(item(
                "确定",
                CardStyle::FormConfirm,
                Action::ConfirmFormField(0),
            ));
            entries.push(item(
                "确定",
                CardStyle::FormConfirm,
                Action::ConfirmFormField(1),
            ));
        } else {
            entries.push(item("保存", CardStyle::FormConfirm, Action::CommitForm));
        }
        entries.push(item("取消", CardStyle::FormToolbar, Action::Back));
        if form.kind == FormKind::Subscription {
            entries.push(item(
                "历史直播",
                CardStyle::FormHistory,
                Action::AddressHistory(InputKind::LiveUrl),
            ));
        }
        if form.editing {
            entries.push(item("输入完成", CardStyle::KeyCap, Action::EndFormInput));
            entries.push(item("删除", CardStyle::KeyCap, Action::Erase));
            entries.push(item("清空", CardStyle::KeyCap, Action::Clear));
            entries.extend(
                "abcdefghijklmnopqrstuvwxyz0123456789:/.-_?&=%#@ABCDEFGHIJKLMNOPQRSTUVWXYZ "
                    .chars()
                    .map(|character| {
                        item(
                            if character == ' ' {
                                "空格".into()
                            } else {
                                character.to_string()
                            },
                            CardStyle::KeyCap,
                            Action::Type(character),
                        )
                    }),
            );
        }
        if self.busy {
            for entry in &mut entries {
                entry.card.enabled = matches!(entry.action, Action::Back);
            }
        }
        self.current.items = entries.into();
        self.current.focus = if self.busy {
            self.current
                .items
                .iter()
                .position(|item| item.card.enabled)
                .unwrap_or(0)
        } else {
            self.current.form.as_ref().map_or(0, |form| form.active)
        };
    }
    pub fn edit_form_field(&mut self, index: usize) -> bool {
        if self.busy {
            return false;
        }
        let Some(form) = &mut self.current.form else {
            return false;
        };
        if index >= form.fields.len() {
            return false;
        }
        form.active = index;
        form.editing = true;
        self.rebuild_form();
        let Some(form) = self.current.form.as_ref() else {
            return false;
        };
        self.current.focus = form.fields.len()
            + if form.kind == FormKind::Subscription {
                4
            } else {
                2
            };
        true
    }
    pub fn end_form_input(&mut self) -> bool {
        let Some(form) = &mut self.current.form else {
            return false;
        };
        if !form.editing {
            return false;
        }
        form.editing = false;
        self.rebuild_form();
        true
    }
    pub fn confirm_form_field(&mut self, index: usize) -> Option<Action> {
        if self.busy {
            return None;
        }
        let form = self.current.form.as_ref()?;
        if form.kind != FormKind::Subscription || index > 1 {
            return None;
        }
        let value = form.value(index)?.trim().to_owned();
        if index == 1 && value.is_empty() {
            self.error(self.generation, "直播源地址不能为空");
            return None;
        }
        let action = Action::Configure {
            subscription_url: (index == 0).then(|| value.clone()),
            live_url: (index == 1).then_some(value),
        };
        self.close_form();
        Some(action)
    }
    pub fn commit_form(&mut self) -> Option<Action> {
        if self.busy {
            return None;
        }
        let form = self.current.form.as_ref()?;
        if form.kind != FormKind::WebDav {
            return None;
        }
        let action = Action::WebDavConfigure {
            base: form.value(0)?.to_owned(),
            username: form.value(1)?.to_owned(),
            password: form.value(2)?.to_owned(),
        };
        // Finish keyboard editing without submitting; then freeze the form
        // while the worker owns this exact explicit save action.
        self.end_form_input();
        // Do not close until the worker confirms that all fields were saved.
        Some(action)
    }
    pub fn close_form(&mut self) {
        if self.current.form.is_none() {
            return;
        }
        if let Some(form) = &mut self.current.form {
            form.editing = false;
        }
        self.back();
    }
    pub fn remote_input_kinds(&self) -> &[InputKind] {
        if self.busy {
            return &[];
        }
        if let Some(form) = &self.current.form {
            return form.kind.fields();
        }
        self.editor
            .as_ref()
            .filter(|editor| FormKind::for_input(editor.kind).is_some())
            .map_or(&[], |editor| std::slice::from_ref(&editor.kind))
    }
    pub fn begin_search(&mut self, keyword: &str) {
        if self.current.page != Page::Search {
            self.open(Page::Search, "搜索", search_items());
        }
        self.editor = Some(Editor::new(InputKind::Search, keyword.to_owned()));
        self.sync_editor_label();
    }
    pub fn begin_input(&mut self, kind: InputKind) {
        self.begin_input_with_text(kind, String::new());
    }
    pub fn begin_input_with_text(&mut self, kind: InputKind, text: String) {
        if matches!(kind, InputKind::Search) {
            self.begin_search(&text);
            return;
        }
        let title = match kind {
            InputKind::SubtitleUrl => "字幕 URL",
            InputKind::SubtitleSearch => "搜索字幕",
            InputKind::Subscription => "订阅 URL",
            InputKind::LiveUrl => "直播 URL",
            InputKind::LivePassword => "直播密码",
            InputKind::WebDavBase => "WebDAV 地址",
            InputKind::WebDavUser => "WebDAV 用户名",
            InputKind::WebDavPassword => "WebDAV 密码",
            InputKind::Search => "搜索",
        };
        let mut entries = vec![
            item("确认提交", CardStyle::KeyCap, Action::Commit),
            item("删除字符", CardStyle::KeyCap, Action::Erase),
        ];
        for c in
            "abcdefghijklmnopqrstuvwxyz0123456789:/.-_?&=%#@ABCDEFGHIJKLMNOPQRSTUVWXYZ ".chars()
        {
            entries.push(item(
                if c == ' ' {
                    "空格".into()
                } else {
                    c.to_string()
                },
                CardStyle::KeyCap,
                Action::Type(c),
            ));
        }
        self.open(Page::Settings, title, entries);
        self.current.kind = SceneKind::Grid;
        self.current.columns = 8;
        self.editor = Some(Editor::new(kind, text));
        self.sync_editor_label();
    }
    pub fn input_kind(&self) -> Option<InputKind> {
        if let Some(form) = &self.current.form {
            return form
                .editing
                .then(|| form.fields.get(form.active).map(|field| field.kind))
                .flatten();
        }
        self.editor.as_ref().map(|editor| editor.kind)
    }
    pub fn fill_input(&mut self, kind: InputKind, text: String) -> bool {
        if self.busy && self.current.form.is_some() {
            return false;
        }
        if let Some(form) = &mut self.current.form {
            return form.fill(kind, text);
        }
        let Some(editor) = &mut self.editor else {
            return false;
        };
        if editor.kind != kind || !editor.fill(text) {
            return false;
        }
        self.sync_editor_label();
        true
    }
    fn sync_editor_label(&mut self) {
        let Some(editor) = &self.editor else {
            return;
        };
        if let SceneKind::Search { keyword, .. } = &mut self.current.kind {
            *keyword = editor.text.clone();
            return;
        }
        self.current.message = if matches!(
            editor.kind,
            InputKind::WebDavPassword | InputKind::LivePassword
        ) {
            "•".repeat(editor.text.chars().take(160).count())
        } else {
            editor
                .text
                .chars()
                .rev()
                .take(160)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        };
    }
    pub fn type_text(&mut self, c: char) {
        if self.busy && self.current.form.is_some() {
            return;
        }
        if let Some(form) = &mut self.current.form {
            if let Some(editor) = form.active_editor() {
                editor.type_text(c);
            }
            return;
        }
        if let Some(editor) = &mut self.editor {
            editor.type_text(c);
        }
        self.sync_editor_label();
    }
    pub fn erase_text(&mut self) {
        if self.busy && self.current.form.is_some() {
            return;
        }
        if let Some(form) = &mut self.current.form {
            if let Some(editor) = form.active_editor() {
                editor.erase();
            }
            return;
        }
        if let Some(editor) = &mut self.editor {
            editor.erase();
        }
        self.sync_editor_label();
    }
    pub fn clear_text(&mut self) {
        if self.busy && self.current.form.is_some() {
            return;
        }
        if let Some(form) = &mut self.current.form {
            if let Some(editor) = form.active_editor() {
                editor.clear();
            }
            return;
        }
        if let Some(editor) = &mut self.editor {
            editor.clear();
        }
        self.sync_editor_label();
    }
    pub fn commit_text(&mut self) -> Option<Action> {
        if self.current.form.is_some() {
            self.end_form_input();
            return None;
        }
        let editor = self.editor.as_ref()?;
        if matches!(editor.kind, InputKind::Search) {
            return Some(Action::Search(editor.text.clone()));
        }
        let editor = self.editor.take()?;
        let action = match editor.kind {
            InputKind::SubtitleUrl => Action::SubtitleUrl(editor.text),
            InputKind::SubtitleSearch => Action::SubtitleSearch(editor.text),
            InputKind::Subscription => Action::Subscription(editor.text),
            InputKind::LiveUrl => Action::LiveUrl(editor.text),
            InputKind::LivePassword => Action::LivePassword(editor.text),
            InputKind::Search => Action::Search(editor.text),
            kind => Action::WebDavSetting {
                field: match kind {
                    InputKind::WebDavBase => "base",
                    InputKind::WebDavUser => "username",
                    _ => "password",
                }
                .into(),
                value: editor.text,
            },
        };
        self.back();
        Some(action)
    }
    fn show_live(&mut self, generation: u64, entries: Vec<Item>, message: String) -> bool {
        let mut groups = Vec::new();
        for entry in &entries {
            if let Action::LiveChannel { channel, .. } = &entry.action {
                if !groups.contains(&channel.group) {
                    groups.push(channel.group.clone());
                }
            }
        }
        self.current = View::new(Page::Live, "直播", Vec::new());
        self.current.kind = SceneKind::Live {
            groups,
            active_group: 0,
            channel_number_osd: String::new(),
            current_channel: String::new(),
            snapshot_visible: false,
            drawer_visible: true,
            cross_group: false,
            channel_reverse: false,
            show_time: true,
            show_net_speed: false,
            connect_timeout: 10,
            player_type: 0,
            clock_text: String::new(),
            network_speed_text: String::new(),
        };
        self.current.live = Some(entries.into());
        self.rebuild_live();
        self.error(generation, message)
    }
    fn rebuild_live(&mut self) {
        self.clear_press();
        let Some(all) = self.current.live.clone() else {
            return;
        };
        let (groups, active_group, has_current_channel) = match &self.current.kind {
            SceneKind::Live {
                groups,
                active_group,
                current_channel,
                ..
            } => (groups.clone(), *active_group, !current_channel.is_empty()),
            _ => return,
        };
        let mut entries: Vec<_> = groups
            .iter()
            .enumerate()
            .map(|(n, g)| {
                let mut entry = item(display(g), CardStyle::LiveGroup, Action::LiveGroup(n));
                if n == active_group {
                    entry.card.badge = Some("当前分组".into());
                }
                entry
            })
            .collect();
        entries.extend(all.iter().filter(|i| matches!(&i.action, Action::LiveChannel { channel, .. } if groups.get(active_group) == Some(&channel.group))).cloned());
        self.current.items = entries.into();
        self.current.columns = 1;
        self.current.focus = groups.len().min(self.current.items.len().saturating_sub(1));
        self.append_live_settings();
        if has_current_channel {
            self.append_live_player_controls();
        }
    }
    fn append_live_settings(&mut self) {
        let SceneKind::Live {
            channel_reverse,
            cross_group,
            show_time,
            show_net_speed,
            connect_timeout,
            player_type,
            ..
        } = &self.current.kind
        else {
            return;
        };
        let mut items: Vec<_> = self.current.items.iter().cloned().collect();
        for (title, subtitle, key, value) in [
            (
                "直播频道反序",
                if *channel_reverse { "开启" } else { "关闭" },
                "live_channel_reverse",
                Value::Bool(!*channel_reverse),
            ),
            (
                "直播跨组换台",
                if *cross_group { "开启" } else { "关闭" },
                "live_cross_group",
                Value::Bool(!*cross_group),
            ),
            (
                "直播显示时间",
                if *show_time { "开启" } else { "关闭" },
                "live_show_time",
                Value::Bool(!*show_time),
            ),
            (
                "直播显示网速",
                if *show_net_speed { "开启" } else { "关闭" },
                "live_show_net_speed",
                Value::Bool(!*show_net_speed),
            ),
        ] {
            items.push(Item {
                card: UiCard::glass(title, subtitle).styled(CardStyle::PlayerControl),
                action: Action::LiveSetting {
                    key: key.into(),
                    value,
                },
            });
        }
        let next_timeout = if *connect_timeout >= 30 {
            5
        } else if *connect_timeout >= 20 {
            30
        } else if *connect_timeout >= 10 {
            20
        } else {
            10
        };
        items.push(Item {
            card: UiCard::glass("直播连接超时", format!("{connect_timeout} 秒"))
                .styled(CardStyle::PlayerControl),
            action: Action::LiveSetting {
                key: "live_connect_timeout".into(),
                value: Value::from(next_timeout),
            },
        });
        let (label, next) = match *player_type {
            10 => ("MX 播放器", 11),
            11 => ("Reex 播放器", 12),
            12 => ("Just 播放器", 13),
            13 => ("附近 TVBox", 0),
            _ => ("内置播放器", 10),
        };
        items.push(Item {
            card: UiCard::glass("直播播放器", label).styled(CardStyle::PlayerControl),
            action: Action::LiveSetting {
                key: "live_play_type".into(),
                value: Value::from(next),
            },
        });
        self.current.items = items.into();
    }
    pub fn live_group(&mut self, index: usize) {
        let SceneKind::Live {
            groups,
            active_group,
            ..
        } = &mut self.current.kind
        else {
            return;
        };
        if index >= groups.len() {
            return;
        }
        *active_group = index;
        self.rebuild_live();
    }
    pub fn select_live_channel(&mut self, channel: &crate::live::Channel, number: usize) {
        let SceneKind::Live {
            groups,
            active_group,
            channel_number_osd,
            current_channel,
            snapshot_visible,
            drawer_visible,
            ..
        } = &mut self.current.kind
        else {
            return;
        };
        *current_channel = channel.name.clone();
        *snapshot_visible = true;
        *channel_number_osd = number.to_string();
        self.live_osd_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(3));
        *drawer_visible = false;
        if let Some(index) = groups.iter().position(|g| g == &channel.group) {
            *active_group = index;
        }
        self.current.live_index = number.saturating_sub(1);
        self.current.live_line = 0;
        let selected_present = self.current.items.iter().any(|item| {
            matches!(
                &item.action,
                Action::LiveChannel { channel: item_channel, .. }
                    if item_channel.group == channel.group
                        && item_channel.name == channel.name
            )
        });
        if !selected_present {
            // A cross-group touch changes active_group while the drawer still
            // contains the previous group's rows. Rebuild before assigning
            // focus so the selected channel is visible and highlighted.
            self.rebuild_live();
        }
        // Keep the drawer selection synchronized with the channel that was
        // tapped.  The live list remains visible behind the player overlay,
        // so leaving focus on the first channel makes a touch on a different
        // row appear to select the wrong item.
        if let Some(index) = self.current.items.iter().position(|item| {
            matches!(
                &item.action,
                Action::LiveChannel { channel: item_channel, .. }
                    if item_channel.group == channel.group
                        && item_channel.name == channel.name
            )
        }) {
            self.current.focus = index;
        }
        self.append_live_player_controls();
    }

    /// Apply the current EPG title returned for a channel after the live page
    /// has opened. EPG is loaded lazily so a large playlist never blocks the
    /// initial channel list.
    pub fn live_epg_update(&mut self, channel_name: &str, title: Option<String>) -> bool {
        let Some(all) = self.current.live.as_mut() else {
            return false;
        };
        let mut changed = false;
        for entry in Arc::make_mut(all).iter_mut() {
            if let Action::LiveChannel { channel, .. } = &mut entry.action {
                if channel.name == channel_name && channel.epg_now != title {
                    Arc::make_mut(channel).epg_now = title.clone();
                    changed = true;
                }
            }
        }
        if changed {
            self.rebuild_live();
        }
        changed
    }

    /// Expire the transient channel number overlay after the same short
    /// confirmation window used by the legacy live player.
    pub fn tick_live_osd(&mut self, now: std::time::Instant) -> bool {
        let Some(deadline) = self.live_osd_until else {
            return false;
        };
        if now < deadline {
            return false;
        }
        self.live_osd_until = None;
        if let SceneKind::Live {
            channel_number_osd, ..
        } = &mut self.current.kind
        {
            if !channel_number_osd.is_empty() {
                channel_number_osd.clear();
                return true;
            }
        }
        false
    }

    pub fn live_snapshot(&mut self, visible: bool) {
        if let SceneKind::Live {
            snapshot_visible, ..
        } = &mut self.current.kind
        {
            *snapshot_visible = visible;
        }
    }

    fn append_live_player_controls(&mut self) {
        if self
            .current
            .items
            .iter()
            .any(|item| matches!(&item.action, Action::LiveTimeshift(_)))
        {
            return;
        }
        let mut items: Vec<_> = self.current.items.iter().cloned().collect();
        // Keep the common ±30 second remote shortcuts while exposing the
        // complete bounded provider window used by the legacy live drawer.
        // Values are relative to the live edge and are capped by
        // `MAX_TIMESHIFT_SECONDS` when converted into the provider URL.
        for (offset, title) in [
            (-3_600_i64, "回退 1 小时"),
            (-1_800, "回退 30 分钟"),
            (-300, "回退 5 分钟"),
            (-30, "回退 30 秒"),
            (30, "前进 30 秒"),
            (300, "前进 5 分钟"),
            (1_800, "前进 30 分钟"),
            (3_600, "前进 1 小时"),
        ] {
            items.push(Item {
                card: UiCard::glass(title, "需要流媒体提供时移窗口")
                    .styled(CardStyle::PlayerControl),
                action: Action::LiveTimeshift(offset),
            });
        }
        self.current.items = items.into();
    }
    pub fn live_options(&mut self, options: crate::runtime::LiveOptions) {
        if let SceneKind::Live {
            groups,
            active_group,
            cross_group,
            channel_reverse,
            show_time,
            show_net_speed,
            connect_timeout,
            player_type,
            ..
        } = &mut self.current.kind
        {
            *active_group = options.group_index.min(groups.len().saturating_sub(1));
            *cross_group = options.cross_group;
            *channel_reverse = options.channel_reverse;
            *show_time = options.show_time;
            *show_net_speed = options.show_net_speed;
            *connect_timeout = options.connect_timeout;
            *player_type = options.player_type;
        }
        self.rebuild_live();
    }
    pub fn live_clock(&mut self, clock: String, network_speed: String) -> bool {
        if let SceneKind::Live {
            clock_text,
            network_speed_text,
            ..
        } = &mut self.current.kind
        {
            let changed = *clock_text != clock || *network_speed_text != network_speed;
            *clock_text = clock;
            *network_speed_text = network_speed;
            return changed;
        }
        false
    }
    pub fn home_clock(&mut self, clock: String) -> bool {
        if let SceneKind::Home { clock_text, .. } = &mut self.current.kind {
            let changed = *clock_text != clock;
            *clock_text = clock;
            return changed;
        }
        false
    }
    /// Commit digits entered from a remote or numeric TV keypad.
    pub fn commit_live_number(&mut self) -> Option<Action> {
        let number = match &self.current.kind {
            SceneKind::Live {
                channel_number_osd, ..
            } => channel_number_osd.parse::<usize>().ok()?,
            _ => return None,
        };
        let all = self.current.live.as_ref()?;
        let entry = all.get(number.checked_sub(1)?)?;
        let action = entry.action.clone();
        if let Action::LiveChannel { channel, number } = &action {
            self.select_live_channel(channel, *number);
            Some(action)
        } else {
            None
        }
    }
    fn next_live(&self, delta: isize) -> Option<Action> {
        let all = self.current.live.as_ref()?;
        if all.is_empty() {
            return None;
        }
        let cross_group = match &self.current.kind {
            SceneKind::Live { cross_group, .. } => *cross_group,
            _ => true,
        };
        let indices = if cross_group {
            (0..all.len()).collect::<Vec<_>>()
        } else {
            let group = match all.get(self.current.live_index)?.action {
                Action::LiveChannel { ref channel, .. } => channel.group.as_str(),
                _ => return None,
            };
            all.iter()
                .enumerate()
                .filter_map(|(index, item)| match &item.action {
                    Action::LiveChannel { channel, .. } if channel.group == group => Some(index),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        if indices.is_empty() {
            return None;
        }
        let current = indices
            .iter()
            .position(|index| *index == self.current.live_index)
            .unwrap_or(0);
        let index = indices[(current as isize + delta).rem_euclid(indices.len() as isize) as usize];
        Some(all[index].action.clone())
    }
    fn next_live_line(&mut self, delta: isize) -> Option<Action> {
        let all = self.current.live.as_ref()?;
        let Action::LiveChannel { channel, .. } = &all.get(self.current.live_index)?.action else {
            return None;
        };
        if channel.urls.is_empty() {
            return None;
        }
        self.current.live_line = (self.current.live_line as isize + delta)
            .rem_euclid(channel.urls.len() as isize) as usize;
        Some(Action::Play {
            source: "__live".into(),
            flag: "live".into(),
            id: channel.urls[self.current.live_line].clone(),
            video_id: channel.name.clone(),
            title: Arc::from(channel.name.as_str()),
            play_index: 0,
            previous_id: None,
            next_id: None,
        })
    }
    pub fn current_live_urls(&self) -> Vec<String> {
        self.current
            .live
            .as_ref()
            .and_then(|entries| entries.get(self.current.live_index))
            .and_then(|entry| match &entry.action {
                Action::LiveChannel { channel, .. } => Some(channel.urls.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }
    pub fn player_status(&mut self, message: String) {
        if self.current.page == Page::Player {
            self.current.message = bounded_message(message);
        }
    }
    pub fn player_snapshot(&mut self, position_ms: u64, paused: bool) -> bool {
        let SceneKind::Player(hud) = &mut self.current.kind else {
            return false;
        };
        let changed = hud.position_ms != position_ms || hud.paused != paused;
        if !changed {
            return false;
        }
        hud.position_ms = position_ms;
        hud.paused = paused;
        // The legacy player uses one stateful play_toggle chip. Keep its
        // visible label synchronized with playback state for both touch and
        // DPAD focus paths.
        let mut items: Vec<Item> = self.current.items.iter().cloned().collect();
        if let Some(control) = items.iter_mut().find(|item| {
            item.card.style == CardStyle::PlayerControl
                && matches!(item.action, Action::Media(MediaAction::Toggle))
        }) {
            control.card.title = if paused { "播放" } else { "暂停" }.into();
            self.current.items = items.into();
        }
        true
    }
    pub fn player_prepared(&mut self, duration_ms: u64, resolution: String) {
        if let SceneKind::Player(hud) = &mut self.current.kind {
            hud.duration_ms = duration_ms;
            hud.resolution_badge = resolution;
        }
    }
    pub fn player_hdr(&mut self, hdr: String) {
        if let SceneKind::Player(hud) = &mut self.current.kind {
            hud.hdr_badge = hdr;
        }
    }
    pub fn player_speed(&mut self, speed_milli: u32) {
        if let SceneKind::Player(hud) = &mut self.current.kind {
            hud.speed_label = format!("x{:.2}", speed_milli as f32 / 1000.0);
        }
    }
    pub fn player_hud(&mut self, hud: PlayerHud) {
        if self.current.page == Page::Player {
            self.current.kind = SceneKind::Player(Box::new(hud));
        }
    }
    pub fn append_player_tracks(
        &mut self,
        generation: u64,
        tracks: &[tvbox_player::session::TrackInfo],
    ) -> bool {
        if generation != self.generation || self.current.page != Page::Player {
            return false;
        }
        let mut items: Vec<_> = self.current.items.iter().cloned().collect();
        for track in tracks.iter().filter(|track| {
            matches!(
                track.kind,
                tvbox_player::session::TrackKind::Audio
                    | tvbox_player::session::TrackKind::Subtitle
            )
        }) {
            let label = match track.kind {
                tvbox_player::session::TrackKind::Audio => "音轨",
                tvbox_player::session::TrackKind::Subtitle => "内嵌字幕",
                _ => continue,
            };
            let title = format!("{label} {}", track.index.saturating_add(1));
            if items
                .iter()
                .any(|item| item.card.style == CardStyle::PlayerControl && item.card.title == title)
            {
                continue;
            }
            items.push(Item {
                card: UiCard::glass(title, track.mime.clone()).styled(CardStyle::PlayerControl),
                action: Action::SelectTrack {
                    kind: track.kind,
                    index: track.index,
                },
            });
        }
        self.replace(generation, items, "已发现内嵌音轨和字幕轨");
        true
    }
    pub fn clear_press(&mut self) -> bool {
        self.pressed.take().is_some()
    }
    /// A visual press never moves focus, dispatches an action or modifies data.
    /// The native pointer owner still pins and checks its original down-target.
    pub fn press_pointer(&mut self, x: f32, y: f32, viewport: UiViewport) -> bool {
        let next = self
            .pointer_hit(x, y, viewport)
            .filter(|index| self.current.items[*index].card.enabled)
            .map(|index| (self.generation, index));
        let changed = self.pressed != next;
        self.pressed = next;
        changed
    }
    pub fn press_focused(&mut self) -> bool {
        let next = self
            .current
            .items
            .get(self.current.focus)
            .filter(|item| item.card.enabled)
            .map(|_| (self.generation, self.current.focus));
        let changed = self.pressed != next;
        self.pressed = next;
        changed
    }
    pub fn back(&mut self) -> bool {
        self.clear_press();
        // HomeActivity exits the temporary VOD history delete mode before
        // changing pages. The next back press then follows normal navigation.
        if self.home_history_delete_mode {
            self.home_history_delete_mode = false;
            return true;
        }
        if self.end_form_input() {
            return true;
        }
        if let SceneKind::Live {
            drawer_visible,
            current_channel,
            ..
        } = &mut self.current.kind
        {
            if *drawer_visible && !current_channel.is_empty() {
                *drawer_visible = false;
                return true;
            }
        }
        // HomeActivity keeps category pages inside the home ViewPager. Back
        // first returns to the "主页" rail, then scrolls a recommendation rail
        // to its first card before allowing the activity to leave the screen.
        if self.current.page == Page::Home {
            if let SceneKind::Home {
                active_tab,
                quick_count,
                ..
            } = &mut self.current.kind
            {
                if *active_tab != 0 {
                    *active_tab = 0;
                    *quick_count = 7;
                    let body = self
                        .current
                        .home
                        .as_deref()
                        .map_or(&[][..], |home| home.recommendations.as_slice());
                    self.current.items = home_items(self.current.home.as_deref(), 0, body).into();
                    self.current.focus = 1;
                    self.advance();
                    return true;
                }
            }
            if self
                .current
                .items
                .get(self.current.focus)
                .is_some_and(|item| item.card.style == CardStyle::Poster)
            {
                if let Some(first) = self
                    .current
                    .items
                    .iter()
                    .position(|item| item.card.style == CardStyle::Poster)
                {
                    if self.current.focus != first {
                        self.current.focus = first;
                        self.advance();
                        return true;
                    }
                }
            }
        }
        if let Some(view) = self.back.pop() {
            self.current = view;
            self.editor = match &self.current.kind {
                SceneKind::Search { keyword, .. } => {
                    Some(Editor::new(InputKind::Search, keyword.clone()))
                }
                _ => None,
            };
            self.advance();
            true
        } else {
            false
        }
    }
    pub fn focus_next(&mut self, reverse: bool) -> bool {
        self.sync_webdav_focus();
        let press_changed = self.clear_press();
        let count = self.current.items.len();
        if count == 0 {
            return press_changed;
        }
        let previous = self.current.focus.min(count.saturating_sub(1));
        self.current.focus = previous;
        for step in 1..=count {
            let index = if reverse {
                (previous + count - step % count) % count
            } else {
                (previous + step) % count
            };
            if self.current.items[index].card.enabled {
                self.current.focus = index;
                break;
            }
        }
        self.current.focus != previous || press_changed
    }
    pub fn key(&mut self, code: i32) -> Option<Action> {
        self.sync_webdav_focus();
        self.clear_press();
        if code == 4 {
            self.back();
            return None;
        }
        if code == 67 && self.editing() {
            self.erase_text();
            return None;
        }
        if self.current.page == Page::Player {
            match code {
                85 | 62 => return Some(Action::Media(MediaAction::Toggle)),
                126 => return Some(Action::Media(MediaAction::Resume)),
                127 => return Some(Action::Media(MediaAction::Pause)),
                86 => return Some(Action::Media(MediaAction::Stop)),
                89 => return Some(Action::Media(MediaAction::SeekBy(-30_000_000))),
                90 => return Some(Action::Media(MediaAction::SeekBy(30_000_000))),
                _ => {}
            }
        }
        if self.current.page == Page::Settings && matches!(code, 21 | 22) {
            let at_edge = if code == 21 {
                self.current.focus % self.current.columns.max(1) == 0
            } else {
                self.current.focus % self.current.columns.max(1) + 1 >= self.current.columns.max(1)
                    || self.current.focus + 1 >= self.current.items.len()
            };
            if at_edge {
                let active = match &self.current.kind {
                    SceneKind::Settings {
                        active_category, ..
                    } => *active_category,
                    _ => 0,
                };
                let next = if code == 21 {
                    active.saturating_sub(1)
                } else {
                    (active + 1).min(SETTINGS_CATEGORIES.len().saturating_sub(1))
                };
                if next != active {
                    self.select_setting_category(next);
                    return None;
                }
            }
        }
        if code == 61 {
            self.focus_next(false);
            return None;
        }
        if let SceneKind::Live {
            drawer_visible: false,
            ..
        } = self.current.kind
        {
            if (7..=16).contains(&code) {
                if let SceneKind::Live {
                    channel_number_osd, ..
                } = &mut self.current.kind
                {
                    if channel_number_osd.len() <= 1 {
                        channel_number_osd.clear();
                    }
                    if channel_number_osd.len() < 3 {
                        channel_number_osd.push_str(&(code - 7).to_string());
                    }
                    self.live_osd_until =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(3));
                }
                return None;
            }
            if code == 66 {
                // OK commits a pending numeric channel entry. With no
                // digits, the same key opens the live drawer like the
                // original remote interaction.
                if let Some(action) = self.commit_live_number() {
                    return Some(action);
                }
            }
            return match code {
                19 => self.next_live(-1),
                20 => self.next_live(1),
                21 => self.next_live_line(-1),
                22 => self.next_live_line(1),
                // Live providers that expose a DVR window accept the same
                // bounded timeshift control as the legacy player.
                89 => Some(Action::LiveTimeshift(-30)),
                90 => Some(Action::LiveTimeshift(30)),
                23 | 66 => {
                    if let SceneKind::Live { drawer_visible, .. } = &mut self.current.kind {
                        *drawer_visible = true;
                    }
                    self.rebuild_live();
                    None
                }
                _ => None,
            };
        }
        if code == 66 && self.current.form.as_ref().is_some_and(|form| form.editing) {
            self.end_form_input();
            return None;
        }
        if self.current.items.is_empty() {
            return None;
        }
        // A provider response can replace the item list while an input event is
        // queued. Clamp a stale focus before every indexed access so that a late
        // remote or touch event cannot terminate the activity.
        if self.current.focus >= self.current.items.len() {
            self.current.focus = self.current.items.len().saturating_sub(1);
        }
        if matches!(code, 23 | 66) {
            let selected = &self.current.items[self.current.focus];
            return selected
                .card
                .enabled
                .then(|| self.library_action(selected.action.clone()));
        }
        if self.busy
            && (self.current.form.is_some()
                || self.current.address_history.is_some()
                || self.current.webdav.is_some())
        {
            return None;
        }
        let style = self.current.items[self.current.focus].card.style;
        let peers: Vec<_> = self
            .current
            .items
            .iter()
            .enumerate()
            .filter_map(|(n, i)| (i.card.style == style).then_some(n))
            .collect();
        let rank = peers
            .iter()
            .position(|n| *n == self.current.focus)
            .unwrap_or(0);
        let columns = self.current.columns;
        let home_list = matches!(
            &self.current.kind,
            SceneKind::Home {
                recommendation_grid: false,
                ..
            }
        );
        let mut next = None;
        if style == CardStyle::HomeAction && matches!(code, 21 | 22) {
            next = peers
                .get(
                    (rank as isize + if code == 21 { -1 } else { 1 })
                        .rem_euclid(peers.len() as isize) as usize,
                )
                .copied();
        } else if self.current.address_history.is_some() {
            if matches!(
                style,
                CardStyle::AddressHistoryValue | CardStyle::AddressHistoryDelete
            ) {
                let row = self.current.focus / 2;
                let offset = usize::from(style == CardStyle::AddressHistoryDelete);
                next = match code {
                    19 if row > 0 => Some((row - 1) * 2 + offset),
                    20 if self
                        .current
                        .address_history
                        .as_ref()
                        .is_some_and(|history| row + 1 < history.config.values.len()) =>
                    {
                        Some((row + 1) * 2 + offset)
                    }
                    21 if offset == 1 => Some(row * 2),
                    22 if offset == 0 => Some(row * 2 + 1),
                    _ => None,
                }
                .filter(|index| self.current.items[*index].card.enabled);
            }
        } else if style == CardStyle::DavEntry {
            next = match code {
                19 if rank > 0 => peers.get(rank - 1).copied(),
                20 => peers.get(rank + 1).copied(),
                _ => None,
            };
        } else if style == CardStyle::KeyCap && self.current.form.is_some() && rank >= 3 {
            let character = rank - 3;
            next = match code {
                19 if character >= 6 => peers.get(rank - 6).copied(),
                20 => peers.get(rank + 6).copied(),
                21 if character > 0 => peers.get(rank - 1).copied(),
                22 => peers.get(rank + 1).copied(),
                _ => None,
            };
        } else if (matches!(
            style,
            CardStyle::Poster | CardStyle::Episode | CardStyle::LiveChannel
        ) && !(home_list && matches!(code, 19 | 20)))
            || matches!(self.current.kind, SceneKind::Grid)
        {
            next = match code {
                19 if rank >= columns => peers.get(rank - columns).copied(),
                20 if rank + columns < peers.len() => peers.get(rank + columns).copied(),
                21 if rank % columns > 0 => peers.get(rank - 1).copied(),
                22 if rank % columns + 1 < columns => peers.get(rank + 1).copied(),
                _ => None,
            };
        } else if style == CardStyle::SettingTile {
            // Settings are a two-column rail. Keep directional navigation on
            // the complete item list so moving past the visible window
            // advances the window instead of getting trapped at its edge.
            next = match code {
                19 if rank >= columns => peers.get(rank - columns).copied(),
                20 if rank + columns < peers.len() => peers.get(rank + columns).copied(),
                21 if rank % columns > 0 => peers.get(rank - 1).copied(),
                22 if rank % columns + 1 < columns => peers.get(rank + 1).copied(),
                _ => None,
            };
        } else if matches!(
            style,
            CardStyle::Tab | CardStyle::EpisodeGroup | CardStyle::LiveGroup
        ) {
            next = match code {
                21 if rank > 0 => peers.get(rank - 1).copied(),
                22 => peers.get(rank + 1).copied(),
                _ => None,
            };
            if style == CardStyle::LiveGroup {
                next = match code {
                    19 if rank > 0 => peers.get(rank - 1).copied(),
                    20 => peers.get(rank + 1).copied(),
                    _ => None,
                };
            }
        }
        if next.is_none() {
            let indices = self.visible_indices();
            let scene = self.scene_for(&indices);
            let local = indices
                .iter()
                .position(|n| *n == self.current.focus)
                .unwrap_or(0);
            next = UiLayout::new(1280, 720, &scene)
                .directional(local, code)
                .and_then(|n| indices.get(n).copied());
        }
        if let Some(next) = next.filter(|index| self.current.items[*index].card.enabled) {
            self.current.focus = next;
        }
        if next.is_some() && self.current.items[self.current.focus].card.style == CardStyle::Tab {
            match self.current.items[self.current.focus].action {
                Action::HomeTab(index) => return Some(Action::HomeTab(index)),
                Action::SelectFlag(index) => return Some(Action::SelectFlag(index)),
                _ => {}
            }
        }
        None
    }
    /// Motion coordinates are framework window/layout pixels, not video-buffer
    /// pixels. Use the exact integer-rounded UI raster mapping used by painting.
    pub fn tap(&mut self, x: f32, y: f32, width: u32, height: u32) -> Option<Action> {
        self.tap_in_viewport(x, y, UiViewport::new(width, height))
    }
    pub fn tap_in_viewport(&mut self, x: f32, y: f32, viewport: UiViewport) -> Option<Action> {
        self.sync_webdav_focus();
        self.clear_press();
        let (width, height) = crate::gpu_ui::raster_size(viewport.width, viewport.height).ok()?;
        let (x, y) = viewport.point_to(width, height, x, y)?;
        if let Some(category) = self.setting_category_at(x, y, viewport, width, height) {
            self.select_setting_category(category);
            return Some(Action::SettingCategory(category));
        }
        if let SceneKind::Live {
            drawer_visible: false,
            ..
        } = self.current.kind
        {
            if let SceneKind::Live { drawer_visible, .. } = &mut self.current.kind {
                *drawer_visible = true;
            }
            self.rebuild_live();
            return None;
        }
        let indices = self.visible_indices();
        let scene = self.scene_for(&indices);
        let local =
            UiLayout::for_viewport(viewport.mapped_to(width, height), &scene).hit_test(x, y)?;
        let absolute = *indices.get(local)?;
        let selected = &self.current.items[absolute];
        if !selected.card.enabled && selected.card.style != CardStyle::HeaderAction {
            return None;
        }
        self.current.focus = absolute;
        Some(self.library_action(selected.action.clone()))
    }
    pub fn pointer_hit(&self, x: f32, y: f32, viewport: UiViewport) -> Option<usize> {
        let (width, height) = crate::gpu_ui::raster_size(viewport.width, viewport.height).ok()?;
        let (x, y) = viewport.point_to(width, height, x, y)?;
        let indices = self.visible_indices();
        let scene = self.scene_for(&indices);
        let local =
            UiLayout::for_viewport(viewport.mapped_to(width, height), &scene).hit_test(x, y)?;
        indices.get(local).copied()
    }
    /// Hover changes only focus. It never performs a source request or plays an
    /// episode; activation is shared with touch and the remote's confirm key.
    pub fn hover(&mut self, x: f32, y: f32, viewport: UiViewport) -> bool {
        let Some(index) = self.pointer_hit(x, y, viewport) else {
            return false;
        };
        if self.current.focus == index || !self.current.items[index].card.enabled {
            return false;
        }
        self.sync_webdav_focus();
        self.clear_press();
        self.current.focus = index;
        true
    }
    pub fn pointer_click(
        &mut self,
        start: (f32, f32),
        end: (f32, f32),
        viewport: UiViewport,
    ) -> Option<Action> {
        if self.current.page == Page::Settings {
            let (width, height) =
                crate::gpu_ui::raster_size(viewport.width, viewport.height).ok()?;
            let start = viewport.point_to(width, height, start.0, start.1)?;
            let end = viewport.point_to(width, height, end.0, end.1)?;
            let start_category =
                self.setting_category_at(start.0, start.1, viewport, width, height);
            let end_category = self.setting_category_at(end.0, end.1, viewport, width, height);
            if start_category.is_some() || end_category.is_some() {
                if start_category == end_category {
                    let category = start_category?;
                    self.select_setting_category(category);
                    return Some(Action::SettingCategory(category));
                }
                return None;
            }
        }
        let initial = self.pointer_hit(start.0, start.1, viewport);
        let final_item = self.pointer_hit(end.0, end.1, viewport);
        // Mouse hover can rewindow a long rail between down/up. If the same
        // physical target now maps to a different index, the caller must cancel;
        // the activity separately pins the down-target for this gesture.
        if initial != final_item
            || (initial.is_none()
                && !matches!(
                    self.current.kind,
                    SceneKind::Live {
                        drawer_visible: false,
                        ..
                    }
                ))
        {
            return None;
        }
        self.tap_in_viewport(end.0, end.1, viewport)
    }
    fn setting_category_at(
        &self,
        x: f32,
        y: f32,
        viewport: UiViewport,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        if self.current.page != Page::Settings {
            return None;
        }
        let mapped = viewport.mapped_to(width, height);
        (0..SETTINGS_CATEGORIES.len()).find(|category| {
            mapped
                .design_rect(60.0, 157.0 + *category as f32 * 88.0, 222.0, 64.0)
                .contains(x, y)
        })
    }
    /// Long press on a title opens the fast search flow used by the legacy
    /// grid and home rails. The card title is copied into the normal bounded
    /// search action, so no separate gesture-only request path is retained.
    pub fn pointer_long_press(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        viewport: UiViewport,
    ) -> Option<Action> {
        let initial = self.pointer_hit(start.0, start.1, viewport)?;
        if self.pointer_hit(end.0, end.1, viewport) != Some(initial) {
            return None;
        }
        let item = self.current.items.get(initial)?;
        if item.card.style == CardStyle::HeaderAction {
            return Some(Action::Open(Page::Settings));
        }
        if !item.card.enabled || !matches!(item.card.style, CardStyle::Poster | CardStyle::Episode)
        {
            return None;
        }
        if self.current.page == Page::Home
            && item.card.style == CardStyle::Poster
            && self
                .current
                .home
                .as_ref()
                .is_some_and(|home| home.recommendation_history)
            && matches!(item.action, Action::Detail { .. })
        {
            if self.home_history_delete_mode {
                if let Action::Detail { source, id } = &item.action {
                    return Some(Action::RemoveLibrary {
                        favorites: false,
                        source: source.clone(),
                        id: id.clone(),
                    });
                }
            }
            return Some(Action::ToggleLibraryDelete { favorites: false });
        }
        let title = item.card.title.trim();
        if matches!(self.current.page, Page::History | Page::Favorites)
            && item.card.style == CardStyle::Poster
        {
            if let Action::Detail { source, id } = &item.action {
                if self.library_delete_mode {
                    return Some(Action::RemoveLibrary {
                        favorites: self.current.page == Page::Favorites,
                        source: source.clone(),
                        id: id.clone(),
                    });
                }
                return Some(Action::ToggleLibraryDelete {
                    favorites: self.current.page == Page::Favorites,
                });
            }
        }
        (!title.is_empty()).then(|| Action::Search(title.chars().take(160).collect()))
    }
    /// A wheel/drag moves through the existing rail/list, never activates cards.
    /// Keep the touched rail as the scrolling owner and preserve page windows.
    pub fn scroll_pointer(
        &mut self,
        start: (f32, f32),
        horizontal: i32,
        vertical: i32,
        viewport: UiViewport,
    ) -> bool {
        let press_changed = self.clear_press();
        if self.busy && self.current.webdav.is_some() {
            return press_changed;
        }
        if matches!(
            self.current.kind,
            SceneKind::Player(_)
                | SceneKind::Live {
                    drawer_visible: false,
                    ..
                }
        ) {
            return press_changed;
        }
        let hit = self.pointer_hit(start.0, start.1, viewport);
        let target = hit.or_else(|| {
            self.current
                .items
                .iter()
                .position(|item| match self.current.kind {
                    SceneKind::Home { .. } | SceneKind::Search { .. } | SceneKind::Grid => {
                        matches!(item.card.style, CardStyle::Poster | CardStyle::GlassButton)
                    }
                    SceneKind::Detail(_) => item.card.style == CardStyle::Episode,
                    SceneKind::Live { .. } => item.card.style == CardStyle::LiveChannel,
                    SceneKind::AddressHistory(_) => {
                        item.card.style == CardStyle::AddressHistoryValue
                    }
                    SceneKind::Form(_) => item.card.style == CardStyle::KeyCap,
                    SceneKind::WebDav(_) => item.card.style == CardStyle::DavEntry,
                    SceneKind::Settings { .. } => item.card.style == CardStyle::SettingTile,
                    _ => false,
                })
        });
        let Some(target) = target else {
            return press_changed;
        };
        let style = self.current.items[target].card.style;
        let (steps, stride) = match style {
            CardStyle::Tab | CardStyle::EpisodeGroup => (
                if horizontal != 0 {
                    horizontal
                } else {
                    vertical
                },
                1,
            ),
            CardStyle::HomeAction => (horizontal, 1),
            CardStyle::Poster
                if matches!(
                    &self.current.kind,
                    SceneKind::Home {
                        recommendation_grid: false,
                        ..
                    }
                ) =>
            {
                (horizontal, 1)
            }
            CardStyle::Poster | CardStyle::Episode => (
                if vertical != 0 { vertical } else { horizontal },
                if vertical != 0 {
                    self.current.columns
                } else {
                    1
                },
            ),
            CardStyle::LiveGroup
            | CardStyle::LiveChannel
            | CardStyle::FilterAction
            | CardStyle::SettingCategory
            | CardStyle::SearchWord => (vertical, 1),
            CardStyle::AddressHistoryValue
            | CardStyle::AddressHistoryDelete
            | CardStyle::DavEntry => (vertical, 1),
            CardStyle::KeyCap if self.current.form.is_some() => (
                if vertical != 0 { vertical } else { horizontal },
                if vertical != 0 { 6 } else { 1 },
            ),
            CardStyle::GlassButton | CardStyle::SettingTile => (
                if vertical != 0 { vertical } else { horizontal },
                if vertical != 0 {
                    self.current.columns
                } else {
                    1
                },
            ),
            _ => return press_changed,
        };
        if steps == 0 {
            return press_changed;
        }
        let peers = self
            .current
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| (item.card.style == style).then_some(index))
            .collect::<Vec<_>>();
        let current = if self
            .current
            .items
            .get(self.current.focus)
            .is_some_and(|item| item.card.style == style)
        {
            self.current.focus
        } else {
            target
        };
        let rank = peers
            .iter()
            .position(|index| *index == current)
            .unwrap_or(0);
        let new_rank = (rank as i64 + i64::from(steps.clamp(-8, 8)) * stride as i64)
            .clamp(0, peers.len().saturating_sub(1) as i64) as usize;
        let focus = peers[new_rank];
        if !self.current.items[focus].card.enabled {
            return press_changed;
        }
        let changed = self.current.focus != focus;
        self.current.focus = focus;
        changed || press_changed
    }
    pub fn pointer_on_seekbar(&self, point: (f32, f32), viewport: UiViewport) -> bool {
        if !matches!(self.current.kind, SceneKind::Player(_)) {
            return false;
        }
        let Ok(raster) = crate::gpu_ui::raster_size(viewport.width, viewport.height) else {
            return false;
        };
        let Some(point) = viewport.point_to(raster.0, raster.1, point.0, point.1) else {
            return false;
        };
        viewport
            .mapped_to(raster.0, raster.1)
            .design_rect(150.0, 580.0, 980.0, 46.0)
            .contains(point.0, point.1)
    }
    /// Original fullscreen progress gestures use 120 seconds across the width;
    /// a press beginning on the transport seekbar instead maps to its duration.
    pub fn pointer_seek(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        viewport: UiViewport,
        origin_ms: u64,
    ) -> Option<u64> {
        let SceneKind::Player(hud) = &self.current.kind else {
            return None;
        };
        if hud.duration_ms == 0 {
            return None;
        }
        let raster = crate::gpu_ui::raster_size(viewport.width, viewport.height).ok()?;
        let start = viewport.point_to(raster.0, raster.1, start.0, start.1)?;
        if !end.0.is_finite() || !end.1.is_finite() {
            return None;
        }
        let end = (
            end.0 * raster.0 as f32 / viewport.width as f32,
            end.1 * raster.1 as f32 / viewport.height as f32,
        );
        let viewport = viewport.mapped_to(raster.0, raster.1);
        let seekbar = viewport.design_rect(150.0, 580.0, 980.0, 46.0);
        let target = if seekbar.contains(start.0, start.1) {
            ((end.0 - seekbar.x) / seekbar.w).clamp(0.0, 1.0) as f64 * hud.duration_ms as f64
        } else {
            let stage = viewport.design_rect(0.0, 0.0, 1280.0, 720.0);
            if stage.w <= 0.0 {
                return None;
            }
            origin_ms as f64 + ((end.0 - start.0) / stage.w) as f64 * 120_000.0
        };
        Some(target.clamp(0.0, hud.duration_ms as f64) as u64)
    }
    pub fn player_position_ms(&self) -> Option<u64> {
        if let SceneKind::Player(hud) = &self.current.kind {
            Some(hud.position_ms)
        } else {
            None
        }
    }
    pub fn live_pointer_fling(&mut self, delta_x: f32) -> Option<Action> {
        if !matches!(
            self.current.kind,
            SceneKind::Live {
                drawer_visible: false,
                ..
            }
        ) || !delta_x.is_finite()
        {
            return None;
        }
        self.next_live_line(if delta_x < 0.0 { -1 } else { 1 })
    }
    fn visible_indices(&self) -> Vec<usize> {
        if let Some(indices) = self.webdav_visible_indices() {
            return indices;
        }
        if let Some(history) = &self.current.address_history {
            let row = match self
                .current
                .items
                .get(self.current.focus)
                .map(|item| &item.action)
            {
                Some(Action::SelectAddressHistory(index) | Action::DeleteAddressHistory(index)) => {
                    *index
                }
                _ => history.focus_row,
            };
            let first = (row / VISIBLE_ADDRESS_HISTORY) * VISIBLE_ADDRESS_HISTORY;
            let mut indices = (first * 2
                ..((first + VISIBLE_ADDRESS_HISTORY).min(history.config.values.len()) * 2))
                .collect::<Vec<_>>();
            indices.push(self.current.items.len() - 1);
            return indices;
        }
        let mut result = Vec::new();
        let mut styles = Vec::new();
        for entry in self.current.items.iter() {
            if !styles.contains(&entry.card.style) {
                styles.push(entry.card.style);
            }
        }
        if matches!(self.current.kind, SceneKind::Grid) {
            let count = self.current.items.len();
            let first = (self.current.focus / self.current.columns).saturating_sub(1)
                * self.current.columns;
            let visible = if self
                .current
                .items
                .iter()
                .any(|i| i.card.style == CardStyle::Poster)
            {
                self.current.columns
            } else {
                self.current.columns * 3
            };
            let first = if visible == self.current.columns {
                (self.current.focus / self.current.columns) * self.current.columns
            } else {
                first
            };
            return (first..(first + visible).min(count)).collect();
        }
        for style in styles {
            let peers: Vec<_> = self
                .current
                .items
                .iter()
                .enumerate()
                .filter_map(|(n, i)| (i.card.style == style).then_some(n))
                .collect();
            let rank = peers
                .iter()
                .position(|n| *n == self.current.focus)
                .unwrap_or_else(|| match (&self.current.kind, style) {
                    (SceneKind::Home { active_tab, .. }, CardStyle::Tab) => *active_tab,
                    (SceneKind::Detail(h), CardStyle::Tab) => h.active_flag,
                    (SceneKind::Detail(h), CardStyle::EpisodeGroup) => h.active_group + 1,
                    (SceneKind::Live { active_group, .. }, CardStyle::LiveGroup) => *active_group,
                    _ => 0,
                })
                .min(peers.len().saturating_sub(1));
            if style == CardStyle::KeyCap && self.current.form.is_some() {
                // Keep the three wide controls fixed; page only character keys.
                // Local layout roles therefore never turn a character into a
                // wide control and every focused character stays on-screen.
                let first = (rank.saturating_sub(3) / 30) * 30;
                result.extend(peers.iter().take(3).copied());
                result.extend(peers.iter().skip(3 + first).take(30).copied());
                continue;
            }
            let limit = match style {
                CardStyle::HeaderAction => 1,
                CardStyle::HomeAction => 7,
                CardStyle::Tab => 3,
                CardStyle::FilterAction => 12,
                CardStyle::DetailAction => 4,
                CardStyle::EpisodeGroup => 6,
                CardStyle::Episode => self.current.columns * 3,
                CardStyle::Poster => {
                    if self.current.page == Page::Search {
                        6
                    } else {
                        5
                    }
                }
                CardStyle::KeyCap => 38,
                CardStyle::SearchWord => 5,
                CardStyle::LiveGroup => 8,
                CardStyle::LiveChannel => 10,
                CardStyle::PlayerControl => 10,
                _ => 12,
            };
            let first = if peers.len() <= limit {
                0
            } else if matches!(
                style,
                CardStyle::Tab | CardStyle::EpisodeGroup | CardStyle::FilterAction
            ) {
                rank.saturating_sub(1)
                    .min(peers.len().saturating_sub(limit))
            } else if matches!(style, CardStyle::Poster | CardStyle::Episode) {
                (rank / self.current.columns) * self.current.columns
            } else {
                rank.saturating_sub(limit / 2)
                    .min(peers.len().saturating_sub(limit))
            };
            result.extend(peers.into_iter().skip(first).take(limit));
        }
        result.sort_unstable();
        result.truncate(MAX_SCENE_ITEMS);
        result
    }
    fn scene_for(&self, indices: &[usize]) -> UiScene {
        UiScene {
            generation: self.generation,
            title: self.current.title.clone(),
            message: self.current.message.clone(),
            footer: if self.busy {
                "正在加载…".into()
            } else {
                String::new()
            },
            items: indices
                .iter()
                .map(|n| self.current.items[*n].card.clone())
                .collect::<Vec<_>>()
                .into(),
            focus_index: indices
                .iter()
                .position(|n| *n == self.current.focus)
                .unwrap_or(0),
            pressed_index: self
                .pressed
                .filter(|(generation, _)| *generation == self.generation)
                .and_then(|(_, index)| indices.iter().position(|n| *n == index))
                .filter(|local| self.current.items[indices[*local]].card.enabled),
            columns: self.current.columns,
            overlay: self.current.page == Page::Player,
            controls_visible: true,
            wallpaper: None,
            kind: if let Some(state) = &self.current.webdav {
                let first = indices
                    .iter()
                    .find_map(|index| match self.current.items[*index].action {
                        Action::SelectDavEntry(row) => Some(row),
                        _ => None,
                    })
                    .unwrap_or(0);
                SceneKind::WebDav(state.scene(first))
            } else if let Some(history) = &self.current.address_history {
                SceneKind::AddressHistory(history.scene())
            } else {
                self.current.form.as_ref().map_or_else(
                    || self.current.kind.clone(),
                    |form| SceneKind::Form(form.scene()),
                )
            },
        }
    }
    pub fn scene(&self) -> Arc<UiScene> {
        Arc::new(self.scene_for(&self.visible_indices()))
    }
}
/// US Android physical-key fallback, shared by local/remote input. Android IME
/// composition is separate; never pretend this maps an arbitrary keyboard layout.
pub fn keyboard_character(code: i32, meta: i32) -> Option<char> {
    if meta & (0x1000 | 0x02) != 0 {
        return None;
    } // control/alt shortcuts are not text
    let shift = meta & (0x01 | 0x40 | 0x80) != 0;
    let upper = shift ^ (meta & 0x100000 != 0);
    match code {
        29..=54 => Some((if upper { b'A' } else { b'a' } + (code - 29) as u8) as char),
        7..=16 if shift => Some(b")!@#$%^&*("[(code - 7) as usize] as char),
        7..=16 => Some((b'0' + (code - 7) as u8) as char),
        62 => Some(' '),
        55 => Some(if shift { '<' } else { ',' }),
        56 => Some(if shift { '>' } else { '.' }),
        68 => Some(if shift { '~' } else { '`' }),
        69 => Some(if shift { '_' } else { '-' }),
        70 => Some(if shift { '+' } else { '=' }),
        71 => Some(if shift { '{' } else { '[' }),
        72 => Some(if shift { '}' } else { ']' }),
        73 => Some(if shift { '|' } else { '\\' }),
        74 => Some(if shift { ':' } else { ';' }),
        75 => Some(if shift { '"' } else { '\'' }),
        76 => Some(if shift { '?' } else { '/' }),
        77 => Some('@'),
        81 => Some('+'),
        144..=153 => Some((b'0' + (code - 144) as u8) as char),
        154 => Some('/'),
        155 => Some('*'),
        156 => Some('-'),
        157 => Some('+'),
        158 => Some('.'),
        161 => Some('='),
        _ => None,
    }
}
fn home_items(data: Option<&HomeData>, active: usize, body: &[Item]) -> Vec<Item> {
    let mut entries = vec![
        item(
            // HomeActivity updates tvName to the active source name after the
            // subscription has loaded. Before a source exists it remains the
            // application title and opens settings when touched.
            data.map_or("影视仓", |h| h.name.as_str()),
            CardStyle::HeaderAction,
            if data.is_some_and(|h| !h.source.is_empty()) {
                // The legacy tvName refreshes the active source and clears any
                // stale home result. Source switching is opened by clicking
                // the already active "主页" rail below.
                Action::Refresh
            } else {
                Action::Open(Page::Settings)
            },
        ),
        item("主页", CardStyle::Tab, Action::HomeTab(0)),
    ];
    // The legacy tvName is a non-focusable header. It is painted as the
    // source name but does not participate in the home focus rail.
    entries[0].card.enabled = false;
    if let Some(data) = data {
        entries.extend(data.categories.iter().enumerate().map(|(n, category)| {
            item(
                category.card.title.clone(),
                CardStyle::Tab,
                Action::HomeTab(n + 1),
            )
        }));
    }
    if let Some(tab) = entries.get_mut(active + 1) {
        tab.card.badge = Some("当前分类".into());
    }
    if active == 0 {
        entries.extend(
            [
                ("历史", Page::History),
                ("直播", Page::Live),
                ("搜索", Page::Search),
                ("推送", Page::Push),
                ("收藏", Page::Favorites),
                ("本地", Page::WebDav),
                ("设置", Page::Settings),
            ]
            .into_iter()
            .map(|(title, page)| item(title, CardStyle::HomeAction, Action::Open(page))),
        );
    }
    entries.extend(body.iter().cloned());
    entries
}

// The legacy SettingActivity exposes one left rail entry ("通用") and keeps
// every setting on that single ModelSettingFragment page. The classifier
// below remains for stable keys, but the page is not split into extra rails.
const SETTINGS_CATEGORIES: [&str; 1] = ["通用"];

fn setting_category(_item: &Item) -> usize {
    // ModelSettingFragment is the only page in the legacy SettingActivity.
    // Keep the classifier hook for callers that build settings dynamically,
    // while every item remains on the single "通用" rail.
    0
}

fn filter_settings_category(all: &[Item], category: usize) -> Vec<Item> {
    if category == 0 {
        return all.to_vec();
    }
    all.iter()
        .filter(|item| setting_category(item) == category)
        .cloned()
        .collect()
}

fn search_items() -> Vec<Item> {
    let mut entries = vec![
        item("指定搜索源", CardStyle::SearchSource, Action::SearchSources),
        item(
            "请输入要搜索的内容",
            CardStyle::SearchInput,
            Action::Edit(InputKind::Search),
        ),
        item("搜索", CardStyle::SearchAction, Action::Commit),
        item("清空", CardStyle::SearchAction, Action::Clear),
        item("刷新", CardStyle::SearchAction, Action::Refresh),
        item("远程搜索", CardStyle::KeyCap, Action::RemoteSearch),
        item("删除", CardStyle::KeyCap, Action::Erase),
    ];
    entries.extend(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"
            .chars()
            .map(|c| item(c.to_string(), CardStyle::KeyCap, Action::Type(c))),
    );
    // The legacy search screen always had a local fallback word panel. Keep
    // it deterministic and offline so the keyboard remains useful when the
    // optional remote hot word endpoint is unavailable.
    for word in [
        "家业",
        "主角",
        "低智商犯罪",
        "苏超",
        "书卷一梦",
        "美人余",
        "藏海传",
        "长安的荔枝",
        "庆余年",
        "凡人修仙传",
    ] {
        entries.push(item(
            word,
            CardStyle::SearchWord,
            Action::Search(word.into()),
        ));
    }
    entries
}
pub fn search_items_with_history(values: &[String]) -> Vec<Item> {
    search_items_with_history_and_hot(values, &[])
}
pub fn search_items_with_history_and_hot(values: &[String], hot: &[String]) -> Vec<Item> {
    let mut entries = search_items();
    let mut seen = std::collections::HashSet::new();
    for value in hot {
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if value.is_empty() || !seen.insert(value.clone()) || entries.len() >= 72 {
            continue;
        }
        entries.push(item(
            value.clone(),
            CardStyle::SearchWord,
            Action::Search(value),
        ));
    }
    // Keep the history panel distinct from the remote hot-word panel while
    // preserving most-recent order.  The legacy screen does not show the same
    // query twice when it appears in both lists.
    for value in values {
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if value.is_empty() || !seen.insert(value.clone()) || entries.len() >= 80 {
            continue;
        }
        entries.push(item(
            value.clone(),
            CardStyle::SearchWord,
            Action::Search(value),
        ));
    }
    entries
}
pub fn search_history_items(values: &[String]) -> Vec<Item> {
    let mut entries = Vec::with_capacity(values.len().min(8));
    for value in values {
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if value.is_empty() || entries.iter().any(|entry: &String| entry == &value) {
            continue;
        }
        entries.push(value);
        if entries.len() == 8 {
            break;
        }
    }
    entries
        .into_iter()
        .map(|value| item(value.clone(), CardStyle::SearchWord, Action::Search(value)))
        .collect()
}
fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(v)) => v.clone(),
        Some(Value::Number(v)) => v.to_string(),
        Some(Value::Bool(v)) => v.to_string(),
        _ => String::new(),
    }
}
fn label(value: &Value, key: &str) -> String {
    display(&text(value, key))
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 8192
}
/// Keep provider filter selections bounded and JSON shaped before they are
/// sent back as a category request or retained in a UI action.
fn bounded_filters(value: Option<&Value>) -> Value {
    let Some(Value::Object(fields)) = value else {
        return Value::Object(serde_json::Map::new());
    };
    if fields.len() > 64 {
        return Value::Object(serde_json::Map::new());
    }
    let mut bounded = serde_json::Map::new();
    for (key, value) in fields {
        if key.len() > 128 || crate::footprint::json(value) > 16 * 1024 {
            continue;
        }
        bounded.insert(key.clone(), value.clone());
    }
    let filters = Value::Object(bounded);
    if crate::footprint::json(&filters) > 64 * 1024 {
        Value::Object(serde_json::Map::new())
    } else {
        filters
    }
}

/// Keep only provider filter selections in a category navigation action.
/// Home responses often place the complete option definition under
/// `class[].filters`. Arrays and nested option objects describe the dialog,
/// they are not values that should be sent back as `extend` on the first
/// category request.
fn selected_filter_values(value: Option<&Value>) -> Value {
    let Some(Value::Object(fields)) = value else {
        return Value::Object(serde_json::Map::new());
    };
    let mut selected = serde_json::Map::new();
    for (key, value) in fields {
        if key.len() > 128 {
            continue;
        }
        if matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
            selected.insert(key.clone(), value.clone());
        }
    }
    bounded_filters(Some(&Value::Object(selected)))
}
fn display(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() && *character != '\u{fffd}')
        .take(256)
        .collect()
}
fn bounded_message(message: String) -> String {
    message.chars().take(2048).collect()
}
fn poster_url(value: &Value) -> Option<String> {
    let url = text(value, "vod_pic");
    (!url.is_empty() && url.len() <= 8192).then_some(url)
}
fn episode_columns(episodes: &[Item]) -> usize {
    let longest = episodes
        .iter()
        .map(|i| {
            i.card
                .title
                .chars()
                .map(|c| if c.is_ascii() { 6usize } else { 12 })
                .sum::<usize>()
        })
        .max()
        .unwrap_or(1);
    (1280 / 3 / (longest + 32)).clamp(2, 6)
}
fn episode_group_size(count: usize, columns: usize) -> usize {
    if count > 400 {
        120
    } else if count > 100 {
        60
    } else if matches!(columns, 3 | 6) {
        30
    } else {
        20
    }
}
pub fn catalog_items(source: &str, document: &Value) -> Vec<Item> {
    document
        .get("list")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                // Keep one page within the retained scene budget. The runtime
                // adds navigation controls and requests the next page on
                // demand, so a large source response never becomes a giant UI
                // allocation.
                .take(60)
                .map(|video| {
                    let title = label(video, "vod_name");
                    let id = text(video, "vod_id");
                    // GridFragment sends entries without a playable id (and
                    // the conventional `msearch:` sentinel) to the fast
                    // search screen. Keeping those cards enabled matters for
                    // providers that use a search-only result row.
                    let action = if id.trim().is_empty() || id.starts_with("msearch:") {
                        Action::Search(title.clone())
                    } else {
                        Action::Detail {
                            source: source.into(),
                            id: id.clone(),
                        }
                    };
                    let mut entry = item(title.clone(), CardStyle::Poster, action);
                    entry.card.subtitle = label(video, "vod_remarks");
                    entry.card.poster_url = poster_url(video);
                    let year = label(video, "vod_year");
                    if !year.is_empty() && year != "0" {
                        entry.card.badge = Some(year);
                    }
                    entry.card.enabled = !title.trim().is_empty()
                        && (id.trim().is_empty() || id.starts_with("msearch:") || valid_id(&id));
                    entry
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Convert the legacy Douban hot rail into search cards. Douban records do not
/// belong to a TVBox source, so the original app opens fast search with the
/// title instead of attempting a detail request with a missing source key.
pub fn douban_items(document: &Value) -> Vec<Item> {
    document
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(25)
                .filter_map(|subject| {
                    let title = display(&text(subject, "title"));
                    if title.trim().is_empty() {
                        return None;
                    }
                    let mut entry = item(title.clone(), CardStyle::Poster, Action::Search(title));
                    let rate = display(&text(subject, "rate"));
                    if !rate.trim().is_empty() {
                        entry.card.subtitle = format!("{rate} 分");
                    }
                    let cover = display(&text(subject, "cover"));
                    if !cover.is_empty() && cover.len() <= 8192 {
                        entry.card.poster_url = Some(format!(
                            "{cover}@User-Agent=Mozilla/5.0@Referer=https://www.douban.com/"
                        ));
                    }
                    Some(entry)
                })
                .collect()
        })
        .unwrap_or_default()
}
pub fn category_items(source: &str, document: &Value) -> Vec<Item> {
    document
        .get("class")
        .and_then(Value::as_array)
        .map(|items| {
            let mut indexed = items.iter().take(127).enumerate().collect::<Vec<_>>();
            indexed.sort_by_key(|(index, category)| {
                (
                    category.get("sort").and_then(Value::as_i64).unwrap_or(-1),
                    *index,
                )
            });
            indexed
                .into_iter()
                .map(|(_, category)| {
                    let mut entry = item(
                        label(category, "type_name"),
                        CardStyle::Tab,
                        Action::Category {
                            source: source.into(),
                            id: text(category, "type_id"),
                            page: 1,
                            filters: selected_filter_values(category.get("filters")),
                        },
                    );
                    entry.card.enabled = valid_id(&text(category, "type_id"));
                    entry
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Apply the optional per-source category order used by the legacy
/// `DefaultConfig.adjustSort`. A source that does not declare an order keeps
/// the provider's class order. When an order is declared, only matching
/// provider categories are exposed, matching the original source filter.
pub fn order_category_items(items: Vec<Item>, order: &[String]) -> Vec<Item> {
    if order.is_empty() {
        return items;
    }
    let mut remaining = items;
    let mut ordered = Vec::with_capacity(remaining.len());
    for name in order.iter().map(String::as_str) {
        let Some(index) = remaining.iter().position(|item| {
            item.card.title == name
                || matches!(&item.action, Action::Category { id, .. } if id == name)
        }) else {
            continue;
        };
        ordered.push(remaining.swap_remove(index));
    }
    ordered
}

/// Render provider supplied category filters as bounded actions. TVBox
/// sources use both the common `{key: [{name, value: [...] }]}` shape and a
/// direct array of filter objects, so accept both without retaining arbitrary
/// provider payloads in the UI scene.
pub fn category_filter_items(
    source: &str,
    category: &str,
    document: &Value,
    selected: &Value,
) -> Vec<Item> {
    let selected = bounded_filters(Some(selected));
    let mut result = Vec::new();
    if selected
        .as_object()
        .is_some_and(|fields| !fields.is_empty())
    {
        result.push(item(
            "清除筛选",
            CardStyle::FilterAction,
            Action::Category {
                source: source.to_owned(),
                id: category.to_owned(),
                page: 1,
                filters: Value::Object(serde_json::Map::new()),
            },
        ));
    }
    let Some(filters) = document.get("filters") else {
        return result;
    };
    let mut groups = Vec::new();
    let mut push_group = |key_hint: &str, value: &Value| {
        if let Some(array) = value.as_array() {
            for entry in array.iter().take(32) {
                let Some(object) = entry.as_object() else {
                    continue;
                };
                let key = object
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(key_hint);
                let name = object
                    .get("name")
                    .or_else(|| object.get("label"))
                    .and_then(Value::as_str)
                    .unwrap_or(key);
                if let Some(options) =
                    parse_filter_options(object.get("value").or_else(|| object.get("values")))
                {
                    groups.push((key.to_owned(), name.to_owned(), options));
                }
            }
        } else if let Some(object) = value.as_object() {
            let key = object
                .get("key")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or(key_hint);
            let name = object
                .get("name")
                .or_else(|| object.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(key);
            let options = parse_filter_options(
                object
                    .get("value")
                    .or_else(|| object.get("values"))
                    .or(Some(value)),
            );
            if let Some(options) = options {
                groups.push((key.to_owned(), name.to_owned(), options));
            }
        }
    };
    match filters {
        Value::Array(array) => {
            for value in array.iter().take(32) {
                push_group("filter", value);
            }
        }
        Value::Object(object) => {
            for (key, value) in object.iter().take(32) {
                push_group(key, value);
            }
        }
        _ => return result,
    }
    for (key, name, options) in groups.into_iter().take(32) {
        for (label, value) in options.into_iter().take(32) {
            let mut next = selected.clone();
            if value.is_empty() {
                next.as_object_mut().map(|fields| fields.remove(&key));
            } else if let Some(fields) = next.as_object_mut() {
                fields.insert(key.clone(), Value::String(value));
            }
            let current = selected
                .get(&key)
                .and_then(Value::as_str)
                .unwrap_or_default();
            let next_value = next.get(&key).and_then(Value::as_str).unwrap_or_default();
            let active = current == next_value;
            let mut entry = item(
                format!("{name} · {label}"),
                CardStyle::FilterAction,
                Action::Category {
                    source: source.to_owned(),
                    id: category.to_owned(),
                    page: 1,
                    filters: bounded_filters(Some(&next)),
                },
            );
            entry.card.subtitle = if active { "已选择" } else { "点击筛选" }.into();
            entry.card.badge = active.then(|| "✓".into());
            result.push(entry);
        }
    }
    result
}

fn parse_filter_options(value: Option<&Value>) -> Option<Vec<(String, String)>> {
    let mut options = Vec::new();
    let mut push = |label: &str, selected: &str| {
        if label.len() <= 128 && selected.len() <= 512 {
            options.push((label.to_owned(), selected.to_owned()));
        }
    };
    match value? {
        Value::Array(array) => {
            for option in array.iter().take(64) {
                if let Some(object) = option.as_object() {
                    let Some(label) = object
                        .get("n")
                        .or_else(|| object.get("name"))
                        .or_else(|| object.get("label"))
                        .and_then(Value::as_str)
                    else {
                        continue;
                    };
                    let selected = object
                        .get("v")
                        .or_else(|| object.get("value"))
                        .and_then(Value::as_str)
                        .unwrap_or(label);
                    push(label, selected);
                } else if let Some(text) = option.as_str() {
                    push(text, text);
                }
            }
        }
        Value::Object(object) => {
            for (label, option) in object.iter().take(64) {
                let selected = option
                    .as_str()
                    .or_else(|| option.get("v").and_then(Value::as_str))
                    .or_else(|| option.get("value").and_then(Value::as_str))
                    .unwrap_or(label);
                push(label, selected);
            }
        }
        _ => {}
    }
    (!options.is_empty()).then_some(options)
}
/// Kept for callers that need a flattened action list; the real detail screen
/// uses DetailModel so line selection does not mix all episodes together.
pub fn episode_items(source: &str, document: &Value) -> Vec<Item> {
    DetailModel::from_document(source, source, document)
        .map(|model| {
            model
                .groups
                .into_iter()
                .flat_map(|g| g.episodes.iter().cloned().collect::<Vec<_>>())
                .collect()
        })
        .unwrap_or_default()
}
pub fn live_items(channels: Vec<crate::live::Channel>) -> Vec<Item> {
    channels
        .into_iter()
        .enumerate()
        .map(|(n, channel)| {
            let title = display(&channel.name);
            let group = display(&channel.group);
            let epg_now = channel.epg_now.clone();
            let source_summary = channel
                .source_names
                .iter()
                .enumerate()
                .filter_map(|(index, name)| {
                    (!name.is_empty()).then(|| format!("线路{}: {}", index + 1, name))
                })
                .collect::<Vec<_>>()
                .join(" · ");
            let mut entry = item(
                title,
                CardStyle::LiveChannel,
                Action::LiveChannel {
                    channel: Arc::new(channel),
                    number: n + 1,
                },
            );
            entry.card.subtitle = epg_now
                .as_deref()
                .map(|program| format!("{group} · {program}"))
                .unwrap_or(group);
            if !source_summary.is_empty() {
                entry.card.subtitle = if entry.card.subtitle.is_empty() {
                    source_summary
                } else {
                    format!("{} · {}", entry.card.subtitle, source_summary)
                };
            }
            entry.card.badge = Some((n + 1).to_string());
            entry
        })
        .collect()
}
#[cfg(test)]
#[path = "ui_webdav_tests.rs"]
mod webdav_tests;

#[cfg(test)]
#[path = "ui_address_history_tests.rs"]
mod address_history_tests;

#[cfg(test)]
#[path = "ui_form_tests.rs"]
mod form_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reopening_same_page_replaces_content_without_duplicate_back_entry() {
        let mut ui = UiController::new();
        ui.open(Page::Catalog, "目录", vec![]);
        assert!(ui.has_back());
        let generation = ui.generation();
        ui.open(
            Page::Catalog,
            "另一组目录",
            vec![Item {
                card: UiCard::glass("条目", ""),
                action: Action::Back,
            }],
        );
        assert!(ui.generation() > generation);
        assert!(ui.has_back());
        assert_eq!(ui.page(), &Page::Catalog);
        assert_eq!(ui.scene().items[0].title, "条目");
        assert!(ui.back());
        assert_eq!(ui.page(), &Page::Home);
        assert!(!ui.back());
    }

    #[test]
    fn settings_categories_keep_every_group_reachable() {
        let mut ui = UiController::new();
        let items = vec![
            Item {
                card: UiCard::glass("订阅 URL", ""),
                action: Action::LoadForm {
                    kind: FormKind::Subscription,
                    active: 0,
                    value: None,
                },
            },
            Item {
                card: UiCard::glass("播放比例", ""),
                action: Action::Setting {
                    key: "play_scale".into(),
                    value: Value::from(1),
                },
            },
            Item {
                card: UiCard::glass("直播显示时间", ""),
                action: Action::Setting {
                    key: "live_show_time".into(),
                    value: Value::Bool(true),
                },
            },
            Item {
                card: UiCard::glass("壁纸", ""),
                action: Action::Setting {
                    key: "wallpaper".into(),
                    value: Value::String(String::new()),
                },
            },
            Item {
                card: UiCard::glass("字幕字号", ""),
                action: Action::Setting {
                    key: "subtitle_text_size".into(),
                    value: Value::from(22),
                },
            },
            Item {
                card: UiCard::glass("调试日志", ""),
                action: Action::Setting {
                    key: "debug".into(),
                    value: Value::Bool(false),
                },
            },
        ];
        let generation = ui.open(Page::Settings, "设置", Vec::new());
        assert!(ui.show(
            generation,
            Page::Settings,
            "设置".into(),
            items,
            String::new()
        ));
        for category in 0..SETTINGS_CATEGORIES.len() {
            assert!(ui.select_setting_category(category));
            assert!(!ui.scene().items.is_empty(), "category {category} is empty");
            assert!(matches!(
                ui.scene().kind,
                SceneKind::Settings {
                    active_category,
                    ..
                } if active_category == category
            ));
        }
    }

    #[test]
    fn remote_fields_only_fill_the_matching_editor_and_require_commit() {
        for kind in [
            InputKind::Subscription,
            InputKind::LiveUrl,
            InputKind::WebDavBase,
            InputKind::WebDavUser,
            InputKind::WebDavPassword,
        ] {
            let mut ui = UiController::new();
            assert!(!ui.fill_input(kind, "not visible".into()));
            ui.begin_input_with_text(kind, "prefill".into());
            let generation = ui.generation();
            assert!(!ui.fill_input(InputKind::Search, "wrong target".into()));
            assert_eq!(ui.editor.as_ref().unwrap().text, "prefill");
            assert!(ui.fill_input(kind, "  remotely filled  ".into()));
            assert_eq!(ui.generation(), generation);
            assert_eq!(ui.input_kind(), Some(kind));
            assert_eq!(ui.editor.as_ref().unwrap().text, "  remotely filled  ");
            let action = ui.commit_text().unwrap();
            let value = match action {
                Action::Subscription(value) | Action::LiveUrl(value) => value,
                Action::WebDavSetting { value, .. } => value,
                _ => panic!("wrong field action"),
            };
            assert_eq!(value, "  remotely filled  ");
            assert!(!ui.editing());
        }
    }

    #[test]
    fn press_rendering_keeps_shared_hit_geometry_at_all_ui_resolutions() {
        let mut ui = UiController::new();
        ui.open(
            Page::Catalog,
            "按压几何",
            vec![Item {
                card: UiCard::glass("确认", ""),
                action: Action::Back,
            }],
        );
        for (width, height) in [(400, 900), (1280, 720), (1920, 1080), (3840, 2160)] {
            let viewport = UiViewport::new(width, height);
            let scene = ui.scene();
            let before = UiLayout::for_viewport(viewport, &scene).rect(0).unwrap();
            assert!(ui.press_pointer(
                before.x + before.w * 0.5,
                before.y + before.h * 0.5,
                viewport
            ));
            let scene = ui.scene();
            assert!(scene.validate());
            assert_eq!(scene.pressed_index, Some(0));
            assert_eq!(
                UiLayout::for_viewport(viewport, &scene).rect(0),
                Some(before)
            );
            ui.clear_press();
        }
    }
    #[test]
    fn pointer_press_is_visual_only_and_clears_on_cancel_focus_and_navigation() {
        let mut ui = UiController::new();
        ui.open(
            Page::Catalog,
            "原版按钮",
            (0..3)
                .map(|n| Item {
                    card: UiCard::glass(format!("按钮{n}"), ""),
                    action: Action::Back,
                })
                .collect(),
        );
        let viewport = UiViewport::new(1280, 720);
        let scene = ui.scene();
        let rect = UiLayout::for_viewport(viewport, &scene).rect(1).unwrap();
        let point = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        let generation = ui.generation();
        assert!(ui.press_pointer(point.0, point.1, viewport));
        assert_eq!(ui.scene().focus_index, 0);
        assert_eq!(ui.scene().pressed_index, Some(1));
        assert_eq!(ui.generation(), generation);
        assert!(ui.scene().validate());
        assert!(ui.clear_press());
        assert!(!ui.clear_press());
        assert!(ui.press_focused());
        assert!(ui.focus_next(false));
        assert_eq!(ui.scene().pressed_index, None);
        assert!(ui.press_focused());
        assert!(matches!(ui.key(66), Some(Action::Back)));
        assert_eq!(ui.scene().pressed_index, None);
        ui.press_focused();
        ui.key(22);
        assert_eq!(ui.scene().pressed_index, None);
        ui.press_focused();
        ui.pending("加载中");
        assert_eq!(ui.scene().pressed_index, None);
        ui.press_focused();
        ui.open(Page::Settings, "设置", Vec::new());
        assert_eq!(ui.scene().pressed_index, None);
    }
    #[test]
    fn press_cannot_target_disabled_cards_and_data_replacement_discards_it() {
        let mut ui = UiController::new();
        let mut disabled = UiCard::glass("不可用", "");
        disabled.enabled = false;
        let generation = ui.open(
            Page::Catalog,
            "禁用状态",
            vec![Item {
                card: disabled,
                action: Action::Back,
            }],
        );
        assert!(!ui.press_focused());
        let viewport = UiViewport::new(1280, 720);
        let scene = ui.scene();
        let rect = UiLayout::for_viewport(viewport, &scene).rect(0).unwrap();
        assert!(!ui.press_pointer(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, viewport));
        assert_eq!(ui.scene().pressed_index, None);
        assert!(ui.replace(
            generation,
            vec![Item {
                card: UiCard::glass("可用", ""),
                action: Action::Back,
            }],
            ""
        ));
        assert!(ui.press_focused());
        ui.error(generation, "状态刷新");
        assert_eq!(ui.scene().pressed_index, Some(0));
        assert!(ui.replace(
            generation,
            vec![Item {
                card: UiCard::glass("新内容", ""),
                action: Action::Back,
            }],
            ""
        ));
        assert_eq!(ui.scene().pressed_index, None);
    }
    #[test]
    fn empty_remote_values_remain_valid_and_are_not_automatically_submitted() {
        let mut ui = UiController::new();
        ui.begin_input_with_text(InputKind::LiveUrl, "https://example.test/old.m3u".into());
        assert!(ui.fill_input(InputKind::LiveUrl, String::new()));
        assert!(ui.editing());
        assert!(matches!(ui.commit_text(), Some(Action::LiveUrl(value)) if value.is_empty()));
    }

    #[test]
    fn complete_remote_value_budget_is_preserved_with_bounded_password_rendering() {
        for kind in [InputKind::Subscription, InputKind::WebDavPassword] {
            let mut ui = UiController::new();
            ui.begin_input(kind);
            let text = "a".repeat(crate::management::REMOTE_INPUT_MAX_UNITS);
            assert!(ui.fill_input(kind, text.clone()));
            assert_eq!(ui.editor.as_ref().unwrap().text, text);
            assert!(ui.scene().validate());
            assert!(ui.scene().message.chars().count() <= 160);
            assert!(!ui.fill_input(kind, format!("{text}x")));
            assert_eq!(ui.editor.as_ref().unwrap().text, text);
            ui.type_text('中');
            assert_eq!(ui.editor.as_ref().unwrap().text, text);
            let action = ui.commit_text().unwrap();
            assert!(
                matches!(action, Action::Subscription(value) | Action::WebDavSetting { value, .. } if value == text)
            );
        }
    }

    #[test]
    fn remote_unicode_limits_match_java_utf16_units_and_editing_stays_bounded() {
        for (character, count) in [
            ('中', crate::management::REMOTE_INPUT_MAX_UNITS),
            ('🎬', crate::management::REMOTE_INPUT_MAX_UNITS / 2),
        ] {
            let mut ui = UiController::new();
            ui.begin_input(InputKind::WebDavPassword);
            let text = character.to_string().repeat(count);
            assert!(ui.fill_input(InputKind::WebDavPassword, text.clone()));
            assert_eq!(ui.editor.as_ref().unwrap().text, text);
            assert_eq!(
                ui.editor.as_ref().unwrap().length,
                crate::management::REMOTE_INPUT_MAX_UNITS
            );
            assert!(ui.scene().validate());
            assert!(!ui.fill_input(InputKind::WebDavPassword, format!("{text}x")));
            ui.erase_text();
            ui.type_text(character);
            assert_eq!(ui.editor.as_ref().unwrap().text, text);
            ui.type_text('x');
            assert_eq!(ui.editor.as_ref().unwrap().text, text);
            ui.clear_text();
            ui.type_text(character);
            assert_eq!(ui.editor.as_ref().unwrap().length, character.len_utf16());
        }
    }

    #[test]
    fn password_scene_is_masked_and_navigation_invalidates_the_old_editor() {
        let mut ui = UiController::new();
        ui.begin_input_with_text(
            InputKind::WebDavPassword,
            "  fixture private value  ".into(),
        );
        assert!(!ui.scene().message.contains("fixture"));
        assert!(ui.scene().message.chars().all(|character| character == '•'));
        let generation = ui.generation();
        ui.open(Page::Home, "Home", vec![]);
        assert_ne!(ui.generation(), generation);
        assert!(!ui.fill_input(InputKind::WebDavPassword, "stale".into()));
        assert!(ui.commit_text().is_none());
    }

    #[test]
    fn home_preserves_all_seven_original_actions_and_wraps_focus() {
        let mut ui = UiController::new();
        let scene = ui.scene();
        assert!(scene.validate());
        let quick: Vec<_> = scene
            .items
            .iter()
            .filter(|c| c.style == CardStyle::HomeAction)
            .map(|c| c.title.as_str())
            .collect();
        assert_eq!(
            quick,
            ["历史", "直播", "搜索", "推送", "收藏", "本地", "设置"]
        );
        ui.key(21);
        assert!(matches!(ui.key(23), Some(Action::Open(Page::Settings))));
        ui.key(22);
        assert!(matches!(ui.key(23), Some(Action::Open(Page::History))));
    }

    #[test]
    fn loaded_home_keeps_source_header_category_rail_and_quick_actions() {
        let mut ui = UiController::new();
        let generation = ui.generation();
        let categories = vec![
            item("电影", CardStyle::Tab, Action::HomeTab(1)),
            item("电视剧", CardStyle::Tab, Action::HomeTab(2)),
        ];
        let recommendations = vec![item(
            "推荐影片",
            CardStyle::Poster,
            Action::Search("推荐影片".into()),
        )];
        assert!(ui.show_home(
            generation,
            HomeData {
                source: "source-id".into(),
                name: "饭太硬".into(),
                wallpaper: None,
                categories,
                recommendations,
                recommendation_grid: false,
                recommendation_history: false,
            },
            String::new(),
        ));
        let scene = ui.scene();
        assert_eq!(
            scene
                .items
                .iter()
                .find(|card| card.style == CardStyle::HeaderAction)
                .map(|card| card.title.as_str()),
            Some("饭太硬")
        );
        let header = scene
            .items
            .iter()
            .position(|card| card.style == CardStyle::HeaderAction)
            .unwrap();
        let rect = UiLayout::new(1280, 720, &scene).rect(header).unwrap();
        assert!(matches!(
            ui.tap(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, 1280, 720),
            Some(Action::Refresh)
        ));
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::Tab)
                .map(|card| card.title.as_str())
                .collect::<Vec<_>>(),
            vec!["主页", "电影", "电视剧"]
        );
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::HomeAction)
                .count(),
            7
        );
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::Poster)
                .count(),
            1
        );
        assert!(matches!(
            ui.select_home_tab(0),
            Some(Action::Open(Page::Sources))
        ));
    }

    #[test]
    fn returning_to_home_tab_does_not_open_source_picker_until_clicked_again() {
        let mut ui = UiController::new();
        let generation = ui.generation();
        assert!(ui.show_home(
            generation,
            HomeData {
                source: "source-id".into(),
                name: "饭太硬".into(),
                wallpaper: None,
                categories: vec![item("电影", CardStyle::Tab, Action::HomeTab(1))],
                recommendations: Vec::new(),
                recommendation_grid: false,
                recommendation_history: false,
            },
            String::new(),
        ));
        assert!(ui.select_home_tab(1).is_some());
        assert!(ui.select_home_tab(0).is_none());
        assert!(matches!(
            ui.select_home_tab(0),
            Some(Action::Open(Page::Sources))
        ));
    }

    #[test]
    fn home_back_returns_from_category_before_leaving_home() {
        let mut ui = UiController::new();
        let generation = ui.generation();
        assert!(ui.show_home(
            generation,
            HomeData {
                source: "source-id".into(),
                name: "饭太硬".into(),
                wallpaper: None,
                categories: vec![item(
                    "电影",
                    CardStyle::Tab,
                    Action::Category {
                        source: "source-id".into(),
                        id: "movie".into(),
                        page: 1,
                        filters: Value::Object(serde_json::Map::new()),
                    },
                )],
                recommendations: vec![],
                recommendation_grid: false,
                recommendation_history: false,
            },
            String::new(),
        ));
        assert!(ui.select_home_tab(1).is_some());
        assert!(ui.back());
        assert!(matches!(
            ui.scene().kind,
            SceneKind::Home { active_tab: 0, .. }
        ));
        assert!(ui.back() == false);
    }

    #[test]
    fn category_results_keep_the_home_rail_and_replace_only_the_body() {
        let mut ui = UiController::new();
        let generation = ui.generation();
        let categories = vec![item(
            "电影",
            CardStyle::Tab,
            Action::Category {
                source: "source-id".into(),
                id: "1".into(),
                page: 1,
                filters: Value::Object(serde_json::Map::new()),
            },
        )];
        assert!(ui.show_home(
            generation,
            HomeData {
                source: "source-id".into(),
                name: "饭太硬".into(),
                wallpaper: None,
                categories,
                recommendations: Vec::new(),
                recommendation_grid: false,
                recommendation_history: false,
            },
            String::new(),
        ));
        assert!(matches!(
            ui.select_home_tab(1),
            Some(Action::Category { source, id, .. }) if source == "source-id" && id == "1"
        ));
        let mut result = item(
            "电影条目",
            CardStyle::Poster,
            Action::Detail {
                source: "source-id".into(),
                id: "movie-1".into(),
            },
        );
        result.card.poster_url = Some("https://example.test/poster.jpg".into());
        assert!(ui.show(
            generation,
            Page::Catalog,
            "影视目录 · 第 1 页".into(),
            vec![result],
            String::new(),
        ));
        assert_eq!(ui.page(), &Page::Home);
        let scene = ui.scene();
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::Tab)
                .map(|card| card.title.as_str())
                .collect::<Vec<_>>(),
            vec!["主页", "电影"]
        );
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::HomeAction)
                .count(),
            0
        );
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|card| card.style == CardStyle::Poster)
                .map(|card| card.title.as_str())
                .collect::<Vec<_>>(),
            vec!["电影条目"]
        );
    }

    #[test]
    fn category_filter_options_stay_out_of_home_poster_waterfall() {
        let mut ui = UiController::new();
        let generation = ui.generation();
        assert!(ui.show_home(
            generation,
            HomeData {
                source: "source-id".into(),
                name: "饭太硬".into(),
                wallpaper: None,
                categories: vec![item("电影", CardStyle::Tab, Action::HomeTab(1))],
                recommendations: Vec::new(),
                recommendation_grid: false,
                recommendation_history: false,
            },
            String::new(),
        ));
        let filter = item(
            "地区 · 日本",
            CardStyle::FilterAction,
            Action::Category {
                source: "source-id".into(),
                id: "1".into(),
                page: 1,
                filters: serde_json::json!({"area": "日本"}),
            },
        );
        let poster = item(
            "电影条目",
            CardStyle::Poster,
            Action::Detail {
                source: "source-id".into(),
                id: "movie-1".into(),
            },
        );
        assert!(ui.show(
            generation,
            Page::Catalog,
            "影视目录 · 第 1 页".into(),
            vec![filter, poster],
            String::new(),
        ));
        let scene = ui.scene();
        let filter_index = scene
            .items
            .iter()
            .position(|card| card.style == CardStyle::FilterAction)
            .unwrap();
        let poster_index = scene
            .items
            .iter()
            .position(|card| card.title == "电影条目")
            .unwrap();
        let layout = UiLayout::new(1280, 720, &scene);
        assert!(layout.rect(filter_index).unwrap().y < 230.0);
        assert!(layout.rect(poster_index).unwrap().y >= 296.0);
    }
    #[test]
    fn detail_keeps_metadata_lines_and_reverse_actions_separate() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::Detail, "", vec![]);
        let model = DetailModel::from_document("s", "站点", &json!({"list":[{"vod_id":"v","vod_name":"影片",
            "vod_pic":"https://example.com/p.jpg","vod_year":2026,"vod_actor":"演员","vod_content":"<p>简介</p>",
            "vod_play_from":"线路一$$$线路二","vod_play_url":"第一集$https://a/1#第二集$https://a/2$$$备用$https://b/1"}]})).unwrap();
        assert!(ui.show_detail(generation, model));
        let scene = ui.scene();
        assert!(scene.validate());
        let SceneKind::Detail(header) = &scene.kind else {
            panic!()
        };
        assert_eq!(header.year, "2026");
        assert_eq!(header.actor, "演员");
        assert_eq!(header.desc, "简介");
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|c| c.style == CardStyle::Episode)
                .count(),
            2
        );
        ui.reverse_episodes();
        let scene = ui.scene();
        assert_eq!(
            scene
                .items
                .iter()
                .find(|c| c.style == CardStyle::Episode)
                .unwrap()
                .title,
            "第二集"
        );
        ui.select_flag(1);
        let scene = ui.scene();
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|c| c.style == CardStyle::Episode)
                .count(),
            1
        );
        assert_eq!(
            scene
                .items
                .iter()
                .find(|c| c.style == CardStyle::Episode)
                .unwrap()
                .title,
            "备用"
        );
    }
    #[test]
    fn favorite_confirmation_updates_detail_without_losing_selection() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::Detail, "", vec![]);
        let model = DetailModel::from_document("s", "来源", &json!({"list":[{"vod_id":"v","vod_name":"影片", "vod_pic":"https://a/p.jpg", "vod_play_from":"线路", "vod_play_url":"第一集$https://a/1"}]})).unwrap();
        ui.show_detail(generation, model);
        ui.current.focus = 3;
        assert!(
            matches!(ui.key(23), Some(Action::Favorite { poster, .. }) if poster == "https://a/p.jpg")
        );
        assert!(!ui.favorite_changed(generation - 1, "s", "v", true));
        assert!(ui.favorite_changed(generation, "s", "v", true));
        assert_eq!(ui.scene().items[3].title, "取消收藏");
        assert_eq!(ui.scene().focus_index, 3);
        assert!(ui.favorite_changed(generation, "s", "v", false));
        assert_eq!(ui.scene().items[3].title, "加入收藏");
    }
    #[test]
    fn real_player_state_updates_preserve_control_labels() {
        let mut ui = UiController::new();
        ui.open(Page::Player, "", vec![]);
        ui.player_hud(PlayerHud {
            episode_title: "第一集".into(),
            speed_label: "x1".into(),
            ..Default::default()
        });
        ui.player_prepared(90_000, "1920 × 1080".into());
        ui.player_hdr("HDR10".into());
        assert!(ui.player_snapshot(12_500, true));
        assert!(!ui.player_snapshot(12_500, true));
        let scene = ui.scene();
        let SceneKind::Player(hud) = &scene.kind else {
            panic!();
        };
        assert_eq!(hud.position_ms, 12_500);
        assert_eq!(hud.duration_ms, 90_000);
        assert_eq!(hud.resolution_badge, "1920 × 1080");
        assert_eq!(hud.hdr_badge, "HDR10");
        assert_eq!(hud.episode_title, "第一集");
        assert_eq!(hud.speed_label, "x1");
        assert!(hud.paused);
    }
    #[test]
    fn search_results_do_not_replace_keyboard_or_keyword() {
        let mut ui = UiController::new();
        ui.begin_search("原文");
        ui.type_text('中');
        assert!(matches!(ui.commit_text(), Some(Action::Search(s)) if s == "原文中"));
        let generation = ui.pending("搜索中");
        assert!(ui.show(
            generation,
            Page::Search,
            "搜索".into(),
            catalog_items(
                "s",
                &json!({"list":[{"vod_id":"1","vod_name":"结果","vod_pic":"https://a/p"}]})
            ),
            String::new()
        ));
        let scene = ui.scene();
        assert!(scene.validate());
        assert_eq!(
            scene
                .items
                .iter()
                .filter(|c| c.style == CardStyle::KeyCap)
                .count(),
            38
        );
        assert!(matches!(&scene.kind, SceneKind::Search { keyword, .. } if keyword == "原文中"));
        ui.open(Page::Detail, "", vec![]);
        ui.back();
        ui.erase_text();
        assert!(matches!(ui.commit_text(), Some(Action::Search(s)) if s == "原文"));
    }
    #[test]
    fn search_only_catalog_rows_open_search_instead_of_disabled_detail() {
        let items = catalog_items(
            "source",
            &json!({
                "list": [
                    {"vod_id": "msearch:飞车", "vod_name": "搜索提示", "vod_remarks": "搜索"},
                    {"vod_name": "无 ID 搜索提示"},
                    {"vod_id": "  ", "vod_name": "空白 ID 搜索提示"}
                ]
            }),
        );
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|item| item.card.enabled));
        assert!(matches!(&items[0].action, Action::Search(value) if value == "搜索提示"));
        assert!(matches!(&items[1].action, Action::Search(value) if value == "无 ID 搜索提示"));
        assert!(matches!(&items[2].action, Action::Search(value) if value == "空白 ID 搜索提示"));
    }
    #[test]
    fn search_history_items_are_bounded_deduplicated_and_trimmed() {
        let values = vec![
            "  第一   部  ".into(),
            "第一 部".into(),
            "".into(),
            "第二部".into(),
        ];
        let items = search_history_items(&values);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].card.title, "第一 部");
        assert_eq!(items[1].card.title, "第二部");
        assert!(matches!(&items[0].action, Action::Search(value) if value == "第一 部"));
    }
    #[test]
    fn search_hot_words_and_history_are_deduplicated() {
        let items = search_items_with_history_and_hot(
            &["  热门片  ".into(), "历史片".into(), "热门片".into()],
            &["热门片".into(), "远程热词".into()],
        );
        let words = items
            .iter()
            .filter(|item| item.card.style == CardStyle::SearchWord)
            .map(|item| item.card.title.as_str())
            .collect::<Vec<_>>();
        assert_eq!(words.iter().filter(|word| **word == "热门片").count(), 1);
        assert!(words.contains(&"远程热词"));
        assert!(words.contains(&"历史片"));
    }
    #[test]
    fn category_items_carry_bounded_provider_filters() {
        let items = category_items(
            "source",
            &serde_json::json!({
                "class": [{"type_id": "movie", "type_name": "电影", "filters": {"area": "全部", "year": "2025"}}]
            }),
        );
        let Action::Category { filters, .. } = &items[0].action else {
            panic!("category action missing");
        };
        assert_eq!(filters["area"], "全部");
        assert_eq!(filters["year"], "2025");
    }

    #[test]
    fn category_items_do_not_submit_filter_option_definitions_as_selections() {
        let items = category_items(
            "source",
            &serde_json::json!({
                "class": [{
                    "type_id": "movie",
                    "type_name": "电影",
                    "filters": {
                        "area": [{"n": "全部", "v": ""}, {"n": "日本", "v": "日本"}],
                        "year": "2025"
                    }
                }]
            }),
        );
        let Action::Category { filters, .. } = &items[0].action else {
            panic!("category action missing");
        };
        assert!(filters.get("area").is_none());
        assert_eq!(filters["year"], "2025");
    }

    #[test]
    fn ordered_categories_follow_legacy_source_order() {
        let items = category_items(
            "source",
            &json!({
                "class": [
                    {"type_id": "1", "type_name": "电视剧"},
                    {"type_id": "2", "type_name": "电影"},
                    {"type_id": "3", "type_name": "综艺"}
                ]
            }),
        );
        let ordered = order_category_items(items, &["电影".into(), "电视剧".into()]);
        assert_eq!(
            ordered
                .iter()
                .map(|item| item.card.title.as_str())
                .collect::<Vec<_>>(),
            vec!["电影", "电视剧"]
        );
        let ordered_by_id = order_category_items(
            category_items(
                "source",
                &json!({
                    "class": [
                        {"type_id": "1", "type_name": "电视剧"},
                        {"type_id": "2", "type_name": "电影"}
                    ]
                }),
            ),
            &["2".into(), "1".into()],
        );
        assert_eq!(
            ordered_by_id
                .iter()
                .map(|item| item.card.title.as_str())
                .collect::<Vec<_>>(),
            vec!["电影", "电视剧"]
        );
    }

    #[test]
    fn douban_home_items_open_search_and_keep_cover_headers() {
        let items = douban_items(&json!({
            "data": [
                {"title": "热门影片", "rate": "8.8", "cover": "https://img.test/a.jpg"},
                {"title": "", "rate": "9.0", "cover": "https://img.test/empty.jpg"}
            ]
        }));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].card.title, "热门影片");
        assert_eq!(items[0].card.subtitle, "8.8 分");
        assert!(matches!(items[0].action, Action::Search(ref title) if title == "热门影片"));
        assert_eq!(
            items[0].card.poster_url.as_deref(),
            Some("https://img.test/a.jpg@User-Agent=Mozilla/5.0@Referer=https://www.douban.com/")
        );
    }
    #[test]
    fn category_filter_items_build_selected_category_actions() {
        let items = category_filter_items(
            "source",
            "movie",
            &serde_json::json!({
                "filters": {
                    "area": [{
                        "key": "area",
                        "name": "地区",
                        "value": [{"n": "全部", "v": ""}, {"n": "日本", "v": "日本"}]
                    }]
                }
            }),
            &serde_json::json!({}),
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].card.title, "地区 · 日本");
        let Action::Category { filters, page, .. } = &items[1].action else {
            panic!("filter action missing");
        };
        assert_eq!(*page, 1);
        assert_eq!(filters["area"], "日本");
    }
    #[test]
    fn category_filter_items_expose_clear_action_for_active_filters() {
        let items = category_filter_items(
            "source",
            "movie",
            &serde_json::json!({"filters": {"area": [{"name": "日本", "value": "日本"}]}}),
            &serde_json::json!({"area": "日本"}),
        );
        assert_eq!(
            items.first().map(|item| item.card.title.as_str()),
            Some("清除筛选")
        );
        let Action::Category { filters, .. } = &items[0].action else {
            panic!("clear action missing");
        };
        assert!(filters.as_object().is_some_and(|fields| fields.is_empty()));
    }

    #[test]
    fn category_filter_items_accept_object_option_maps() {
        let items = category_filter_items(
            "source",
            "movie",
            &serde_json::json!({
                "filters": {
                    "area": {
                        "全部": "",
                        "日本": "jp"
                    }
                }
            }),
            &serde_json::json!({}),
        );
        assert_eq!(items.len(), 2);
        let Action::Category { filters, .. } = &items[1].action else {
            panic!("object filter option missing");
        };
        assert_eq!(filters["area"], "jp");
    }
    #[test]
    fn remote_and_touch_select_the_same_physical_target_at_4k() {
        let mut ui = UiController::new();
        let scene = ui.scene();
        let index = scene.items.iter().position(|c| c.title == "推送").unwrap();
        let r = UiLayout::new(3840, 2160, &scene).rect(index).unwrap();
        assert!(matches!(
            ui.tap(r.x + r.w / 2.0, r.y + r.h / 2.0, 3840, 2160),
            Some(Action::Open(Page::Push))
        ));
        assert!(matches!(ui.key(23), Some(Action::Open(Page::Push))));
        assert!(ui.tap(f32::NAN, 0.0, 3840, 2160).is_none());
    }
    #[test]
    fn touch_uses_the_same_rounded_ui_raster_and_content_bounds_as_painting() {
        for (width, height) in [(4096, 2160), (3440, 1440), (1080, 1920), (2777, 1357)] {
            let mut ui = UiController::new();
            let scene = ui.scene();
            let index = scene
                .items
                .iter()
                .position(|card| card.title == "推送")
                .unwrap();
            let viewport =
                UiViewport::new(width, height).with_content(Some(crate::ui_layout::UiRect {
                    x: 30.0,
                    y: 40.0,
                    w: width as f32 - 60.0,
                    h: height as f32 - 80.0,
                }));
            let raster = crate::gpu_ui::raster_size(width, height).unwrap();
            let layout = UiLayout::for_viewport(viewport.mapped_to(raster.0, raster.1), &scene);
            let rect = layout.rect(index).unwrap();
            let to_window = |x: f32, y: f32| {
                (
                    x * width as f32 / raster.0 as f32,
                    y * height as f32 / raster.1 as f32,
                )
            };
            for (x, y) in [
                (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
                (rect.x + rect.w * 0.01, rect.y + rect.h * 0.01),
                (rect.x + rect.w * 0.99, rect.y + rect.h * 0.99),
            ] {
                let (x, y) = to_window(x, y);
                assert!(matches!(
                    ui.tap_in_viewport(x, y, viewport),
                    Some(Action::Open(Page::Push))
                ));
                assert!(matches!(ui.key(23), Some(Action::Open(Page::Push))));
            }
            assert!(ui.tap_in_viewport(0.0, 0.0, viewport).is_none());
        }
    }
    #[test]
    fn a_1080p_ui_does_not_rewrite_the_4k_player_source_badge() {
        let mut ui = UiController::new();
        ui.open(Page::Player, "", vec![]);
        ui.player_hud(PlayerHud {
            resolution_badge: "3840 × 2160".into(),
            ..Default::default()
        });
        let scene = ui.scene();
        let _layout = UiLayout::new(1920, 1080, &scene);
        let SceneKind::Player(hud) = &scene.kind else {
            panic!()
        };
        assert_eq!(hud.resolution_badge, "3840 × 2160");
        // A UI geometry test, not a claim about decoded buffers or HDMI output.
        assert_eq!(crate::gpu_ui::raster_size(3840, 2160), Ok((1920, 1080)));
    }
    #[test]
    fn mouse_hover_and_click_share_remote_targets_without_hover_activation() {
        let mut ui = UiController::new();
        let scene = ui.scene();
        let viewport = UiViewport::new(3440, 1440);
        let index = scene
            .items
            .iter()
            .position(|card| card.title == "推送")
            .unwrap();
        let raster = crate::gpu_ui::raster_size(viewport.width, viewport.height).unwrap();
        let rect = UiLayout::for_viewport(viewport.mapped_to(raster.0, raster.1), &scene)
            .rect(index)
            .unwrap();
        let point = (
            (rect.x + rect.w * 0.5) * viewport.width as f32 / raster.0 as f32,
            (rect.y + rect.h * 0.5) * viewport.height as f32 / raster.1 as f32,
        );
        let generation = ui.generation();
        assert!(ui.hover(point.0, point.1, viewport));
        assert_eq!(ui.page(), &Page::Home);
        assert_eq!(ui.generation(), generation);
        assert!(!ui.hover(point.0, point.1, viewport)); // idle hover needs no repaint
        assert!(matches!(ui.key(23), Some(Action::Open(Page::Push))));
        assert!(matches!(
            ui.pointer_click(point, point, viewport),
            Some(Action::Open(Page::Push))
        ));
        assert!(ui.pointer_click(point, (0.0, 0.0), viewport).is_none());
        assert!(ui.pointer_click((0.0, 0.0), point, viewport).is_none());
    }
    #[test]
    fn mouse_wheel_and_touch_drag_navigate_large_lists_without_activation() {
        let mut ui = UiController::new();
        ui.open(
            Page::Catalog,
            "目录",
            (0..200)
                .map(|index| Item {
                    card: UiCard::glass(index.to_string(), "").styled(CardStyle::Poster),
                    action: Action::Back,
                })
                .collect(),
        );
        let viewport = UiViewport::new(1920, 1080);
        for _ in 0..45 {
            let scene = ui.scene();
            let rect = UiLayout::for_viewport(viewport, &scene)
                .rect(scene.focus_index)
                .unwrap();
            ui.scroll_pointer(
                (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
                0,
                1,
                viewport,
            );
            assert_eq!(ui.page(), &Page::Catalog);
            let scene = ui.scene();
            assert!(UiLayout::for_viewport(viewport, &scene)
                .rect(scene.focus_index)
                .is_some());
        }
        assert!(ui.current.focus >= 195);
        let current = ui.current.focus;
        assert!(!ui.scroll_pointer((0.0, 0.0), 0, 0, viewport));
        assert_eq!(ui.current.focus, current);
        assert!(ui.scroll_pointer((0.0, 0.0), 0, -8, viewport));
        assert!(ui.current.focus < current);
    }
    #[test]
    fn keyboard_remote_confirm_delete_tab_and_media_keys_use_real_actions() {
        let mut ui = UiController::new();
        let focus = ui.current.focus;
        assert!(ui.focus_next(false));
        assert!(ui.focus_next(true));
        assert_eq!(ui.current.focus, focus);
        ui.begin_search("abc");
        ui.key(67);
        assert!(matches!(ui.commit_text(), Some(Action::Search(value)) if value == "ab"));
        assert_eq!(keyboard_character(29, 0), Some('a'));
        assert_eq!(keyboard_character(29, 1), Some('A'));
        assert_eq!(keyboard_character(29, 0x100000), Some('A'));
        assert_eq!(keyboard_character(29, 0x100001), Some('a'));
        assert_eq!(keyboard_character(14, 1), Some('&'));
        assert_eq!(keyboard_character(74, 1), Some(':'));
        assert_eq!(keyboard_character(76, 1), Some('?'));
        assert_eq!(keyboard_character(29, 0x1000), None);
        assert_eq!(keyboard_character(145, 0), Some('1'));
        ui.open(Page::Player, "", vec![]);
        assert!(matches!(
            ui.key(85),
            Some(Action::Media(MediaAction::Toggle))
        ));
        assert!(matches!(
            ui.key(126),
            Some(Action::Media(MediaAction::Resume))
        ));
        assert!(matches!(
            ui.key(127),
            Some(Action::Media(MediaAction::Pause))
        ));
        assert!(matches!(
            ui.key(89),
            Some(Action::Media(MediaAction::SeekBy(-30_000_000)))
        ));
    }
    #[test]
    fn native_seek_gestures_preserve_duration_and_do_not_resize_video() {
        let mut ui = UiController::new();
        ui.open(Page::Player, "", vec![]);
        ui.player_hud(PlayerHud {
            duration_ms: 300_000,
            resolution_badge: "3840 × 2160".into(),
            ..Default::default()
        });
        let viewport = UiViewport::new(1920, 1080);
        let point = |x, y| {
            let rect = viewport.design_rect(x, y, 0.0, 0.0);
            (rect.x, rect.y)
        };
        assert_eq!(
            ui.pointer_seek(point(300.0, 603.0), point(640.0, 603.0), viewport, 0),
            Some(150_000)
        );
        assert_eq!(
            ui.pointer_seek(point(100.0, 300.0), point(740.0, 300.0), viewport, 30_000),
            Some(90_000)
        );
        assert_eq!(
            ui.pointer_seek(point(100.0, 300.0), point(-900.0, 300.0), viewport, 30_000),
            Some(0)
        );
        assert!(ui
            .pointer_seek(point(100.0, 300.0), (f32::NAN, 0.0), viewport, 30_000)
            .is_none());
        let scene = ui.scene();
        let SceneKind::Player(hud) = &scene.kind else {
            panic!()
        };
        assert_eq!(hud.resolution_badge, "3840 × 2160");
    }
    #[test]
    fn stale_events_cannot_replace_a_newer_screen() {
        let mut ui = UiController::new();
        let old = ui.pending("旧任务");
        ui.open(Page::Settings, "设置", vec![]);
        assert!(!ui.show_home(
            old,
            HomeData {
                source: "".into(),
                name: "".into(),
                wallpaper: None,
                categories: vec![],
                recommendations: vec![],
                recommendation_grid: false,
                recommendation_history: false,
            },
            "".into()
        ));
        assert_eq!(ui.page(), &Page::Settings);
    }
    #[test]
    fn long_grids_keep_focus_visible_without_flattening_chrome() {
        let mut ui = UiController::new();
        let mut videos = Vec::new();
        for n in 0..200 {
            videos.push(json!({"vod_id":n,"vod_name":format!("影片{n}")}));
        }
        let generation = ui.generation();
        ui.show_home(
            generation,
            HomeData {
                source: "s".into(),
                name: "站点".into(),
                wallpaper: None,
                categories: vec![],
                recommendations: catalog_items("s", &json!({"list":videos})),
                recommendation_grid: false,
                recommendation_history: false,
            },
            String::new(),
        );
        ui.key(20);
        for _ in 0..30 {
            ui.key(20);
            let scene = ui.scene();
            assert!(scene.validate());
            assert!(UiLayout::new(1280, 720, &scene)
                .rect(scene.focus_index)
                .is_some());
        }
    }
    #[test]
    fn live_keeps_groups_all_lines_and_channel_switching() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::Live, "直播", vec![]);
        let channels = vec![
            crate::live::Channel {
                name: "一台".into(),
                group: "分组".into(),
                urls: vec!["https://a/1".into(), "https://a/2".into()],
                source_names: vec![],
                logo: None,
                epg_id: None,
                epg_now: None,
                password: None,
            },
            crate::live::Channel {
                name: "二台".into(),
                group: "分组".into(),
                urls: vec!["https://b/1".into()],
                source_names: vec![],
                logo: None,
                epg_id: None,
                epg_now: None,
                password: None,
            },
        ];
        let entries = live_items(channels);
        let Action::LiveChannel { channel, number } = entries[0].action.clone() else {
            panic!()
        };
        ui.show(generation, Page::Live, "直播".into(), entries, "".into());
        ui.select_live_channel(&channel, number);
        assert!(matches!(ui.key(22), Some(Action::Play { id, .. }) if id == "https://a/2"));
        assert!(ui.key(9).is_none());
        assert!(matches!(
            ui.key(66),
            Some(Action::LiveChannel { number: 2, .. })
        ));
        ui.select_live_channel(&channel, number);
        assert!(matches!(
            ui.key(20),
            Some(Action::LiveChannel { number: 2, .. })
        ));
        ui.key(23);
        assert!(ui.scene().validate());
    }

    #[test]
    fn live_ok_without_numeric_entry_opens_drawer() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::Live, "直播", vec![]);
        let channels = vec![crate::live::Channel {
            name: "一台".into(),
            group: "分组".into(),
            urls: vec!["https://a/1".into()],
            source_names: vec![],
            logo: None,
            epg_id: None,
            epg_now: None,
            password: None,
        }];
        ui.show(
            generation,
            Page::Live,
            "直播".into(),
            live_items(channels),
            "".into(),
        );
        // The live list opens as a drawer. Select the first channel to enter
        // the player view before checking the no digit OK behavior.
        let channel = crate::live::Channel {
            name: "一台".into(),
            group: "分组".into(),
            urls: vec!["https://a/1".into()],
            source_names: vec![],
            logo: None,
            epg_id: None,
            epg_now: None,
            password: None,
        };
        ui.select_live_channel(&channel, 1);
        let _ = ui.tick_live_osd(std::time::Instant::now() + std::time::Duration::from_secs(4));
        assert!(ui.key(66).is_none());
        assert!(matches!(
            ui.scene().kind,
            crate::ui_scene::SceneKind::Live {
                drawer_visible: true,
                ..
            }
        ));
    }

    #[test]
    fn live_channel_number_osd_expires_after_deadline() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::Live, "直播", vec![]);
        let channels = vec![crate::live::Channel {
            name: "一台".into(),
            group: "分组".into(),
            urls: vec!["https://a/1".into()],
            source_names: vec![],
            logo: None,
            epg_id: None,
            epg_now: None,
            password: None,
        }];
        ui.show(
            generation,
            Page::Live,
            "直播".into(),
            live_items(channels),
            "".into(),
        );
        let channel = crate::live::Channel {
            name: "一台".into(),
            group: "分组".into(),
            urls: vec!["https://a/1".into()],
            source_names: vec![],
            logo: None,
            epg_id: None,
            epg_now: None,
            password: None,
        };
        ui.select_live_channel(&channel, 1);
        let _ = ui.key(7);
        assert!(matches!(
            ui.scene().kind,
            crate::ui_scene::SceneKind::Live { ref channel_number_osd, .. }
                if channel_number_osd == "0"
        ));
        assert!(!ui.tick_live_osd(std::time::Instant::now()));
        assert!(ui.tick_live_osd(std::time::Instant::now() + std::time::Duration::from_secs(4)));
        assert!(matches!(
            ui.scene().kind,
            crate::ui_scene::SceneKind::Live { ref channel_number_osd, .. }
                if channel_number_osd.is_empty()
        ));
    }

    #[test]
    fn library_delete_mode_converts_detail_activation_to_remove() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::History, "观看历史", vec![]);
        let mut entry = Item {
            card: UiCard::glass("影片", "").styled(CardStyle::Poster),
            action: Action::Detail {
                source: "source".into(),
                id: "id".into(),
            },
        };
        entry.card.enabled = true;
        assert!(ui.show(
            generation,
            Page::History,
            "观看历史".into(),
            vec![entry],
            "".into()
        ));
        assert!(matches!(ui.key(66), Some(Action::Detail { .. })));
        assert!(ui.toggle_library_delete(false));
        assert!(matches!(
            ui.key(66),
            Some(Action::RemoveLibrary {
                favorites: false,
                ..
            })
        ));
    }

    #[test]
    fn pointer_long_press_reaches_history_delete_toggle() {
        let mut ui = UiController::new();
        let generation = ui.open(Page::History, "观看历史", vec![]);
        let entry = Item {
            card: UiCard::glass("影片", "").styled(CardStyle::Poster),
            action: Action::Detail {
                source: "source".into(),
                id: "id".into(),
            },
        };
        assert!(ui.show(
            generation,
            Page::History,
            "观看历史".into(),
            vec![entry],
            "".into()
        ));
        let viewport = UiViewport::new(1280, 720);
        let scene = ui.scene();
        let rect = UiLayout::for_viewport(viewport, &scene).rect(0).unwrap();
        let point = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        assert!(matches!(
            ui.pointer_long_press(point, point, viewport),
            Some(Action::ToggleLibraryDelete { favorites: false })
        ));
    }
}
