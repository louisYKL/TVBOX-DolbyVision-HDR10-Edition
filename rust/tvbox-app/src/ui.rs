//! Rust-owned TV navigation and view data. NativeActivity forwards keys here;
//! background services return generation-tagged data, never mutate the UI.

use crate::ui_scene::{UiCard, UiScene, MAX_SCENE_ITEMS};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Sources,
    Catalog,
    Detail,
    Search,
    Live,
    History,
    Favorites,
    WebDav,
    Settings,
    Player,
}
#[derive(Clone, Copy, Debug)]
pub enum InputKind {
    SubtitleUrl,
    Subscription,
    Search,
    WebDavBase,
    WebDavUser,
    WebDavPassword,
}
struct Editor {
    kind: InputKind,
    text: String,
}
#[derive(Clone, Copy, Debug)]
pub enum MediaAction {
    Pause,
    Resume,
    SeekBy(i64),
    Stop,
}
#[derive(Clone, Debug)]
pub enum Action {
    SubtitleUrl(String),
    SubtitleOffset(i64),
    SubtitleOff,
    Media(MediaAction),
    Edit(InputKind),
    Type(char),
    Erase,
    Commit,
    Subscription(String),
    WebDavSetting {
        field: String,
        value: String,
    },
    Open(Page),
    LoadHome(String),
    Category {
        source: String,
        id: String,
        page: u32,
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
    },
    BrowseDav(String),
    DavMedia {
        url: String,
        title: String,
    },
    Search(String),
    Favorite {
        source: String,
        id: String,
        title: String,
    },
    Refresh,
    Setting {
        key: String,
        value: Value,
    },
}
impl Action {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::Subscription(value)
            | Self::Search(value)
            | Self::LoadHome(value)
            | Self::BrowseDav(value)
            | Self::SubtitleUrl(value) => value.capacity(),
            Self::DavMedia { url, title } => url.capacity() + title.capacity(),
            Self::WebDavSetting { field, value } => field.capacity() + value.capacity(),
            Self::Category { source, id, .. } | Self::Detail { source, id } => {
                source.capacity() + id.capacity()
            }
            Self::Play {
                source,
                flag,
                id,
                video_id,
                title,
            } => {
                source.capacity()
                    + flag.capacity()
                    + id.capacity()
                    + video_id.capacity()
                    + title.len()
            }
            Self::Favorite { source, id, title } => {
                source.capacity() + id.capacity() + title.capacity()
            }
            Self::Setting { key, value } => {
                key.capacity().saturating_add(crate::footprint::json(value))
            }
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
            .saturating_add(self.card.badge.as_ref().map(String::capacity).unwrap_or(0))
            .saturating_add(self.action.retained_bytes())
    }
}
#[derive(Clone, Debug)]
struct View {
    page: Page,
    title: String,
    message: String,
    items: Arc<[Item]>,
    focus: usize,
    first: usize,
    columns: usize,
}
impl View {
    fn new(page: Page, title: impl Into<String>, items: Vec<Item>) -> Self {
        Self {
            page,
            title: title.into(),
            message: String::new(),
            items: items.into(),
            focus: 0,
            first: 0,
            columns: 4,
        }
    }
}
pub struct UiController {
    current: View,
    back: Vec<View>,
    generation: u64,
    busy: bool,
    editor: Option<Editor>,
}
impl Default for UiController {
    fn default() -> Self {
        Self::new()
    }
}
impl UiController {
    pub fn new() -> Self {
        let menu = [
            ("订阅与来源", Page::Sources),
            ("影视目录", Page::Catalog),
            ("搜索", Page::Search),
            ("直播", Page::Live),
            ("观看历史", Page::History),
            ("收藏", Page::Favorites),
            ("WebDAV", Page::WebDav),
            ("设置", Page::Settings),
        ];
        let items = menu
            .into_iter()
            .map(|(title, page)| Item {
                card: UiCard {
                    title: title.into(),
                    subtitle: String::new(),
                    badge: None,
                    enabled: true,
                },
                action: Action::Open(page),
            })
            .collect();
        Self {
            current: View::new(Page::Home, "TVBox", items),
            back: Vec::new(),
            generation: 1,
            busy: false,
            editor: None,
        }
    }
    pub fn player_status(&mut self, message: String) {
        if self.current.page == Page::Player {
            self.current.message = message;
        }
    }
    pub fn has_back(&self) -> bool {
        !self.back.is_empty()
    }
    pub fn show(
        &mut self,
        generation: u64,
        page: Page,
        title: String,
        items: Vec<Item>,
        message: String,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        self.current.page = page;
        self.current.title = title;
        self.replace(generation, items, message)
    }
    pub fn begin_input(&mut self, kind: InputKind) {
        let title = match kind {
            InputKind::SubtitleUrl => "字幕 URL",
            InputKind::Subscription => "订阅 URL",
            InputKind::Search => "搜索关键词",
            InputKind::WebDavBase => "WebDAV URL",
            InputKind::WebDavUser => "WebDAV 用户名",
            InputKind::WebDavPassword => "WebDAV 密码",
        };
        let mut items = Vec::new();
        items.push(Item {
            card: UiCard {
                title: "确认提交".into(),
                subtitle: String::new(),
                badge: None,
                enabled: true,
            },
            action: Action::Commit,
        });
        items.push(Item {
            card: UiCard {
                title: "删除字符".into(),
                subtitle: String::new(),
                badge: None,
                enabled: true,
            },
            action: Action::Erase,
        });
        for character in
            "abcdefghijklmnopqrstuvwxyz0123456789:/.-_?&=%#@ABCDEFGHIJKLMNOPQRSTUVWXYZ ".chars()
        {
            items.push(Item {
                card: UiCard {
                    title: if character == ' ' {
                        "空格".into()
                    } else {
                        character.to_string()
                    },
                    subtitle: String::new(),
                    badge: None,
                    enabled: true,
                },
                action: Action::Type(character),
            });
        }
        self.open(Page::Settings, title, items);
        self.editor = Some(Editor {
            kind,
            text: String::new(),
        });
    }
    pub fn editing(&self) -> bool {
        self.editor.is_some()
    }
    pub fn type_text(&mut self, character: char) {
        if let Some(editor) = &mut self.editor {
            let max = match editor.kind {
                InputKind::SubtitleUrl | InputKind::Subscription | InputKind::WebDavBase => 8192,
                _ => 512,
            };
            if editor.text.len() + character.len_utf8() <= max {
                editor.text.push(character);
            }
            self.current.message = if matches!(editor.kind, InputKind::WebDavPassword) {
                "•".repeat(editor.text.chars().count())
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
    }
    pub fn erase_text(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.text.pop();
            self.current.message = if matches!(editor.kind, InputKind::WebDavPassword) {
                "•".repeat(editor.text.chars().count())
            } else {
                editor.text.chars().take(160).collect()
            };
        }
    }
    pub fn commit_text(&mut self) -> Option<Action> {
        let editor = self.editor.take()?;
        let action = match editor.kind {
            InputKind::SubtitleUrl => Action::SubtitleUrl(editor.text),
            InputKind::Subscription => Action::Subscription(editor.text),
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
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn page(&self) -> &Page {
        &self.current.page
    }
    pub fn open(&mut self, page: Page, title: impl Into<String>, items: Vec<Item>) -> u64 {
        if self.back.len() == 16
            || self
                .back
                .iter()
                .map(|view| {
                    view.items
                        .iter()
                        .map(Item::retained_bytes)
                        .fold(0usize, usize::saturating_add)
                })
                .fold(0usize, usize::saturating_add)
                > 8 * 1024 * 1024
        {
            self.back.remove(0);
        }
        self.editor = None;
        self.back.push(self.current.clone());
        self.current = View::new(page, title, items);
        self.advance();
        self.generation
    }
    fn advance(&mut self) {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("UI generation exhausted");
        self.busy = false;
    }
    pub fn pending(&mut self, message: impl Into<String>) -> u64 {
        self.advance();
        self.busy = true;
        self.current.message = message.into();
        self.generation
    }
    /// A stale source/search/seek completion cannot replace a newer page.
    pub fn replace(
        &mut self,
        generation: u64,
        items: Vec<Item>,
        message: impl Into<String>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        self.current.items = items.into();
        self.current.focus = 0;
        self.current.first = 0;
        self.current.message = message.into();
        self.busy = false;
        true
    }
    pub fn error(&mut self, generation: u64, message: impl Into<String>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.current.message = message.into();
        self.busy = false;
        true
    }
    pub fn back(&mut self) -> bool {
        if let Some(view) = self.back.pop() {
            self.editor = None;
            self.current = view;
            self.advance();
            true
        } else {
            false
        }
    }
    pub fn key(&mut self, code: i32) -> Option<Action> {
        if code == 4 {
            self.back();
            return None;
        }
        let count = self.current.items.len();
        if count == 0 {
            return None;
        }
        match code {
            19 => self.current.focus = self.current.focus.saturating_sub(self.current.columns),
            20 => self.current.focus = (self.current.focus + self.current.columns).min(count - 1),
            21 => self.current.focus = self.current.focus.saturating_sub(1),
            22 => self.current.focus = (self.current.focus + 1).min(count - 1),
            23 | 66 => {
                let item = &self.current.items[self.current.focus];
                if item.card.enabled {
                    return Some(item.action.clone());
                }
            }
            _ => {}
        }
        let visible = 12;
        if self.current.focus < self.current.first {
            self.current.first = (self.current.focus / self.current.columns) * self.current.columns;
        }
        if self.current.focus >= self.current.first + visible {
            self.current.first = ((self.current.focus - visible + self.current.columns)
                / self.current.columns)
                * self.current.columns;
        }
        None
    }
    pub fn scene(&self) -> Arc<UiScene> {
        let first = self.current.first.min(self.current.items.len());
        let cards: Vec<_> = self
            .current
            .items
            .iter()
            .skip(first)
            .take(12.min(MAX_SCENE_ITEMS))
            .map(|item| item.card.clone())
            .collect();
        Arc::new(UiScene {
            generation: self.generation,
            title: self.current.title.clone(),
            message: self.current.message.clone(),
            footer: if self.busy {
                "正在处理… 返回键可取消当前页面".into()
            } else {
                "方向键选择 · 确认打开 · 返回上一级".into()
            },
            items: cards.into(),
            focus_index: self.current.focus.saturating_sub(first),
            columns: self.current.columns,
            overlay: self.current.page == Page::Player,
            controls_visible: true,
        })
    }
}
fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}
fn label(value: &Value, key: &str) -> String {
    text(value, key).chars().take(256).collect()
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 8192
}
fn display(value: &str) -> String {
    value.chars().take(256).collect()
}
pub fn catalog_items(source: &str, document: &Value) -> Vec<Item> {
    document
        .get("list")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(4096)
                .map(|item| Item {
                    card: UiCard {
                        title: label(item, "vod_name"),
                        subtitle: label(item, "vod_remarks"),
                        badge: None,
                        enabled: valid_id(&text(item, "vod_id")),
                    },
                    action: Action::Detail {
                        source: source.into(),
                        id: text(item, "vod_id"),
                    },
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
            items
                .iter()
                .take(1024)
                .map(|item| Item {
                    card: UiCard {
                        title: label(item, "type_name"),
                        subtitle: String::new(),
                        badge: None,
                        enabled: valid_id(&text(item, "type_id")),
                    },
                    action: Action::Category {
                        source: source.into(),
                        id: text(item, "type_id"),
                        page: 1,
                    },
                })
                .collect()
        })
        .unwrap_or_default()
}
pub fn episode_items(source: &str, document: &Value) -> Vec<Item> {
    let Some(video) = document
        .get("list")
        .and_then(Value::as_array)
        .and_then(|list| list.first())
    else {
        return Vec::new();
    };
    let title: Arc<str> = Arc::from(text(video, "vod_name"));
    let from = text(video, "vod_play_from");
    let urls = text(video, "vod_play_url");
    let flags: Vec<_> = from.split("$$$").collect();
    let mut items = vec![Item {
        card: UiCard {
            title: "加入收藏".into(),
            subtitle: display(&title),
            badge: None,
            enabled: valid_id(&text(video, "vod_id")),
        },
        action: Action::Favorite {
            source: source.into(),
            id: text(video, "vod_id"),
            title: title.to_string(),
        },
    }];
    for (index, group) in urls.split("$$$").enumerate() {
        let flag = flags.get(index).copied().unwrap_or("");
        for (episode, line) in group.split('#').filter(|line| !line.is_empty()).enumerate() {
            if items.len() == 4096 {
                return items;
            }
            let (name, url) = line
                .split_once('$')
                .map(|(name, url)| (name.to_string(), url))
                .unwrap_or_else(|| (format!("第 {} 集", episode + 1), line));
            items.push(Item {
                card: UiCard {
                    title: display(&name),
                    subtitle: display(flag),
                    badge: None,
                    enabled: valid_id(url),
                },
                action: Action::Play {
                    source: source.into(),
                    flag: flag.into(),
                    id: url.into(),
                    video_id: text(video, "vod_id"),
                    title: title.clone(),
                },
            });
        }
    }
    items
}
