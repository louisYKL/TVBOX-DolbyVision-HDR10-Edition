//! WebDAV is a separate original-style list, not the generic settings grid.
use super::*;

impl UiController {
    pub fn open_webdav(&mut self, mode: DavMode, start: String) -> bool {
        let Some(state) = DavState::new(mode, start) else {
            return false;
        };
        self.open(Page::WebDav, mode.title(), Vec::new());
        self.current.kind = SceneKind::WebDav(state.scene(0));
        self.current.webdav = Some(state);
        self.current.columns = 1;
        self.rebuild_webdav();
        true
    }
    pub fn show_webdav(&mut self, generation: u64, listing: Arc<DavListing>) -> bool {
        if generation != self.generation || !self.busy || self.current.webdav.is_none() {
            return false;
        }
        if !listing.validate() {
            return self.error(generation, "WebDAV 目录超过界面预算或路径无效");
        }
        let Some(state) = self.current.webdav.as_mut() else {
            return false;
        };
        if !state.apply(listing) {
            return self.error(generation, "WebDAV 目录已变化，请刷新后重试");
        }
        self.busy = false;
        let Some(state) = self.current.webdav.as_ref() else {
            return false;
        };
        let Some(listing) = state.listing.as_ref() else {
            return self.error(generation, "WebDAV 目录为空，请刷新后重试");
        };
        self.current.message = if !listing.configured() {
            "请先在设置中填写 AList WebDAV 地址和账号".into()
        } else if listing.entries.is_empty() {
            if state.mode == DavMode::SubtitlePicker {
                "此目录没有支持的字幕文件"
            } else {
                "此目录为空"
            }
            .into()
        } else {
            String::new()
        };
        self.rebuild_webdav();
        let Some(state) = self.current.webdav.as_ref() else {
            return false;
        };
        if state
            .listing
            .as_ref()
            .is_some_and(|listing| !listing.entries.is_empty())
        {
            self.current.focus = state.mode.header_count() + state.focus_row;
        }
        true
    }
    pub(super) fn sync_webdav_focus(&mut self) {
        if let Some(Item {
            action: Action::SelectDavEntry(index),
            ..
        }) = self.current.items.get(self.current.focus)
        {
            if let Some(state) = &mut self.current.webdav {
                state.focus_row = *index;
            }
        }
    }
    pub(super) fn rebuild_webdav(&mut self) {
        self.clear_press();
        let Some(state) = &self.current.webdav else {
            return;
        };
        let mut entries = vec![item("返回", CardStyle::DavBack, Action::Back)];
        if state.mode == DavMode::Browser {
            entries.push(item(
                "设置",
                CardStyle::DavSettings,
                Action::LoadForm {
                    kind: FormKind::WebDav,
                    active: 0,
                    value: None,
                },
            ));
        }
        let mut refresh = item("刷新", CardStyle::DavRefresh, Action::DavRefresh);
        refresh.card.enabled = state.can_refresh();
        entries.push(refresh);
        if let Some(listing) = &state.listing {
            entries.extend(listing.entries.iter().enumerate().map(|(index, entry)| {
                let mut value = item(
                    crate::ui_webdav::display_value(&entry.name),
                    CardStyle::DavEntry,
                    Action::SelectDavEntry(index),
                );
                value.card.subtitle = if entry.directory {
                    "文件夹".into()
                } else {
                    crate::ui_webdav::size_label(entry.size)
                };
                value.card.badge = Some(if entry.directory { "目录" } else { "文件" }.into());
                value
            }));
        }
        if self.busy {
            for entry in &mut entries {
                entry.card.enabled = matches!(entry.action, Action::Back);
            }
            self.current.focus = 0;
        } else {
            self.current.focus = self.current.focus.min(entries.len().saturating_sub(1));
        }
        self.current.items = entries.into();
    }
    pub fn browse_webdav(&mut self, target: String) -> Option<(String, DavMode)> {
        if self.busy {
            return None;
        }
        self.sync_webdav_focus();
        let state = self.current.webdav.as_mut()?;
        state.enter(&target).then_some((target, state.mode))
    }
    pub fn refresh_webdav(&mut self) -> Option<(String, DavMode)> {
        if self.busy {
            return None;
        }
        self.sync_webdav_focus();
        let state = self.current.webdav.as_mut()?;
        state.refresh().map(|directory| (directory, state.mode))
    }
    pub fn webdav_blocks_back(&self) -> bool {
        self.busy
            && self
                .current
                .webdav
                .as_ref()
                .is_some_and(DavState::has_parent)
    }
    pub fn webdav_parent(&mut self) -> Option<(String, DavMode)> {
        if self.busy {
            return None;
        }
        let state = self.current.webdav.as_mut()?;
        state.parent().map(|directory| (directory, state.mode))
    }
    pub fn reload_webdav_after_settings(&mut self) -> Option<(String, DavMode)> {
        let state = self.current.webdav.as_mut()?;
        state.reload().then_some((String::new(), state.mode))
    }
    pub fn select_webdav_entry(&mut self, index: usize) -> Option<Action> {
        if self.busy {
            return None;
        }
        let state = self.current.webdav.as_mut()?;
        let listing = state.listing.as_ref()?;
        let entry = listing.entries.get(index)?;
        state.focus_row = index;
        self.current.focus = state.mode.header_count() + index;
        if state.mode == DavMode::Browser && entry.directory {
            return Some(Action::BrowseDav(entry.url.to_string()));
        }
        if state.mode == DavMode::Browser && !crate::ui_webdav::is_video(&entry.name) {
            self.error(self.generation, "此文件不是可播放的视频");
            return None;
        }
        if state.mode == DavMode::SubtitlePicker
            && (entry.directory || !crate::ui_webdav::is_subtitle(&entry.name))
        {
            return None;
        }
        Some(Action::DavSelect {
            listing: Arc::clone(listing),
            index,
        })
    }
    pub fn webdav_playback_ready(&mut self, generation: u64, message: String) -> bool {
        if generation != self.generation || !self.busy || self.current.webdav.is_none() {
            return false;
        }
        self.error(generation, message);
        let Some(state) = self.current.webdav.as_ref() else {
            return false;
        };
        self.current.focus = state.mode.header_count() + state.focus_row;
        self.current.focus = self
            .current
            .focus
            .min(self.current.items.len().saturating_sub(1));
        true
    }
    pub fn complete_webdav_subtitle(&mut self, generation: u64) -> bool {
        if generation != self.generation
            || !self.busy
            || !self
                .current
                .webdav
                .as_ref()
                .is_some_and(|state| state.mode == DavMode::SubtitlePicker)
        {
            return false;
        }
        self.back();
        self.error(self.generation, "外挂字幕已载入")
    }
    pub fn subtitle_label(&mut self, label: &str) {
        if let SceneKind::Player(hud) = &mut self.current.kind {
            hud.subtitle_label = label.into();
        }
    }
    pub(super) fn webdav_visible_indices(&self) -> Option<Vec<usize>> {
        let state = self.current.webdav.as_ref()?;
        let header = state.mode.header_count();
        let row = match self
            .current
            .items
            .get(self.current.focus)
            .map(|item| &item.action)
        {
            Some(Action::SelectDavEntry(index)) => *index,
            _ => state.focus_row,
        };
        let first = (row / VISIBLE_DAV_ENTRIES) * VISIBLE_DAV_ENTRIES;
        let total = state
            .listing
            .as_ref()
            .map_or(0, |listing| listing.entries.len());
        let mut indices = (0..header).collect::<Vec<_>>();
        indices
            .extend((first..(first + VISIBLE_DAV_ENTRIES).min(total)).map(|index| header + index));
        Some(indices)
    }
}
