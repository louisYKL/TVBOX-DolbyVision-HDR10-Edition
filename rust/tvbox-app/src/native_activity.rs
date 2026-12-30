//! Rust NativeActivity entry and lifecycle/input ownership.
//!
//! Framework callbacks run on Android's main thread. Rendering uses one Rust
//! worker and retained ANativeWindow references. Window destruction flushes the
//! worker before returning; there is no C++ activity adapter or app JNI call.

use crate::ndk::*;
use crate::render_worker::{DrawResult, FrameTarget, RenderWorker};
use crate::ui::{Item, MediaAction};
use crate::ui_scene::UiCard;
use crate::{
    runtime,
    ui::{Action, Page},
};
use crate::{shell, ui::UiController, ui_scene::UiScene};
use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use tvbox_player::session::{
    android::{PlaybackSession, VideoWindow},
    SessionCommand, SessionConfig, SessionEvent,
};

#[repr(C)]
struct Timespec {
    seconds: isize,
    nanos: isize,
}
#[repr(C)]
struct TimerSpec {
    interval: Timespec,
    initial: Timespec,
}

#[link(name = "c")]
extern "C" {
    fn eventfd(value: u32, flags: i32) -> i32;
    fn timerfd_create(clock: i32, flags: i32) -> i32;
    fn timerfd_settime(fd: i32, flags: i32, value: *const TimerSpec, old: *mut TimerSpec) -> i32;
    fn read(fd: i32, data: *mut c_void, size: usize) -> isize;
    fn write(fd: i32, data: *const c_void, size: usize) -> isize;
}
use std::ffi::{c_int, c_void};

struct WindowReference {
    window: *mut c_void,
    scene: Arc<UiScene>,
    subtitle: Option<crate::subtitle::SubtitleHandle>,
    media_generation: u64,
    position_ms: u64,
    subtitle_offset: i64,
    source_id: u64,
    track_id: u64,
}
#[derive(Default)]
struct GpuOwner {
    renderer: Option<crate::gpu_ui::UiRenderer>,
    window: usize,
    width: u32,
    height: u32,
    selection: Vec<usize>,
    retired: Vec<crate::gpu_ui::UiRetirement>,
}
// An ANativeWindow reference may be used by the producer/render thread. Each
// reference is acquired on the callback thread and released by its Rust owner.
unsafe impl Send for WindowReference {}

impl WindowReference {
    unsafe fn acquire(window: *mut c_void, scene: Arc<UiScene>) -> Self {
        unsafe { ANativeWindow_acquire(window) };
        Self {
            window,
            scene,
            subtitle: None,
            media_generation: 0,
            position_ms: 0,
            subtitle_offset: 0,
            source_id: 0,
            track_id: 0,
        }
    }
}
impl Drop for WindowReference {
    fn drop(&mut self) {
        unsafe { ANativeWindow_release(self.window) };
    }
}
impl FrameTarget for WindowReference {
    type Owner = GpuOwner;
    fn reset(owner: &mut GpuOwner) {
        owner.retired.retain(|retired| !retired.is_detached());
        if let Some(renderer) = owner.renderer.take() {
            if let Ok(retired) = renderer.retire() {
                owner.retired.push(retired);
            }
        }
        owner.window = 0;
    }
    fn render(&mut self, snapshot: &shell::TvboxShellSnapshot, owner: &mut GpuOwner) -> DrawResult {
        let (width, height) = (
            snapshot.surface_width.max(1) as u32,
            snapshot.surface_height.max(1) as u32,
        );
        if owner.window != self.window as usize || owner.width != width || owner.height != height {
            Self::reset(owner);
            owner.retired.retain(|retired| !retired.is_detached());
            if owner.retired.len() >= 2 {
                return DrawResult::Retry;
            }
            match unsafe { crate::gpu_ui::UiRenderer::new(self.window, width, height) } {
                Ok(renderer) => {
                    owner.renderer = Some(renderer);
                    owner.window = self.window as usize;
                    owner.width = width;
                    owner.height = height;
                }
                Err(_) => return DrawResult::Failed,
            }
        }
        let renderer = owner.renderer.as_mut().unwrap();
        let result = if let Some(handle) = &self.subtitle {
            let Some(mut track) = handle.try_lock() else {
                return DrawResult::Retry;
            };
            track.set_timeline(tvbox_subtitle::Timeline::new(
                self.media_generation,
                self.subtitle_offset,
            ));
            if track
                .select_into(
                    self.position_ms,
                    self.media_generation,
                    &mut owner.selection,
                )
                .is_err()
            {
                return DrawResult::Failed;
            }
            let mut overlay =
                crate::gpu_ui::SubtitleOverlay::empty(self.media_generation, self.position_ms);
            overlay.source_id = self.source_id;
            overlay.track_id = self.track_id;
            match &mut *track {
                crate::subtitle::Track::Text(track) => {
                    let cues = owner
                        .selection
                        .iter()
                        .take(32)
                        .filter_map(|&index| {
                            track.render(index, self.media_generation).ok().flatten()
                        })
                        .collect::<Vec<_>>();
                    overlay.content = crate::gpu_ui::SubtitleContent::Text(&cues);
                    renderer.draw_with_subtitles(&self.scene, &overlay)
                }
                crate::subtitle::Track::Ass(track) => {
                    let cues = owner
                        .selection
                        .iter()
                        .take(32)
                        .filter_map(|&index| {
                            track.render(index, self.media_generation).ok().flatten()
                        })
                        .collect::<Vec<_>>();
                    overlay.content = crate::gpu_ui::SubtitleContent::Ass {
                        header: track.header(),
                        cues: &cues,
                    };
                    renderer.draw_with_subtitles(&self.scene, &overlay)
                }
                crate::subtitle::Track::Pgs(track) => {
                    if let Some(&index) = owner.selection.last() {
                        let frame = match track.render(index, self.media_generation) {
                            Ok(frame) => frame,
                            Err(_) => return DrawResult::Failed,
                        };
                        overlay.content = crate::gpu_ui::SubtitleContent::Bitmap(&frame);
                        renderer.draw_with_subtitles(&self.scene, &overlay)
                    } else {
                        renderer.draw(&self.scene)
                    }
                }
            }
        } else {
            renderer.draw(&self.scene)
        };
        match result {
            Ok(true) => DrawResult::Complete,
            Ok(false) => DrawResult::Retry,
            Err(_) => DrawResult::Failed,
        }
    }
}

struct ActivityState {
    shell: shell::ShellState,
    ui: UiController,
    runtime: Option<runtime::Runtime>,
    management: crate::management::ManagementBridge,
    local_server: Option<tvbox_network::LocalServer>,
    services_fd: Arc<OwnedFd>,
    timer_fd: OwnedFd,
    media: Option<PlaybackSession>,
    retiring_media: Option<PlaybackSession>,
    pending_player: Option<(u64, String, serde_json::Value)>,
    video_visible: bool,
    media_status: String,
    history: Option<tvbox_config::user_state::LibraryRecord>,
    history_saved_at: std::time::Instant,
    resume_position_us: Option<i64>,
    subtitle: Option<crate::subtitle::SubtitleHandle>,
    subtitle_offset: i64,
    source_serial: u64,
    subtitle_serial: u64,
    controls_touched: std::time::Instant,
    active_source: Option<String>,
    renderer: RenderWorker<WindowReference>,
    window: *mut c_void,
    input_queue: *mut c_void,
}

impl ActivityState {
    fn timer(&self, enabled: bool) {
        let value = TimerSpec {
            interval: Timespec {
                seconds: 0,
                nanos: if enabled { 250_000_000 } else { 0 },
            },
            initial: Timespec {
                seconds: 0,
                nanos: if enabled { 250_000_000 } else { 0 },
            },
        };
        unsafe { timerfd_settime(self.timer_fd.as_raw_fd(), 0, &value, std::ptr::null_mut()) };
    }
    fn save_history(&mut self, force: bool) {
        if !force && self.history_saved_at.elapsed() < std::time::Duration::from_secs(10) {
            return;
        }
        let Some(record) = &mut self.history else {
            return;
        };
        if let Some(media) = &self.media {
            if let Ok(snapshot) = media.snapshot() {
                record.position_ms = (snapshot.position_us.max(0) as u64) / 1000;
            }
        }
        record.updated_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        if let Some(runtime) = &self.runtime {
            if runtime
                .record_history(self.ui.generation(), record.clone())
                .is_ok()
            {
                self.history_saved_at = std::time::Instant::now();
            }
        }
    }
    fn prepare_player(&mut self, generation: u64, source: String, result: serde_json::Value) {
        if generation != self.ui.generation() {
            return;
        }
        let parse = result
            .get("parse")
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
            })
            .unwrap_or(0);
        if parse != 0 {
            self.ui
                .error(generation, "该播放信息要求解析服务，不能伪装成直连视频");
            return;
        }
        let mut controls: Vec<Item> = [
            ("暂停", MediaAction::Pause),
            ("继续", MediaAction::Resume),
            ("后退 30 秒", MediaAction::SeekBy(-30_000_000)),
            ("快进 30 秒", MediaAction::SeekBy(30_000_000)),
            ("停止", MediaAction::Stop),
        ]
        .into_iter()
        .map(|(title, action)| Item {
            card: UiCard {
                title: title.into(),
                subtitle: String::new(),
                badge: None,
                enabled: true,
            },
            action: Action::Media(action),
        })
        .collect();
        controls.extend([
            Item {
                card: UiCard {
                    title: "外挂字幕".into(),
                    subtitle: "输入 SRT / VTT / ASS / SUP URL".into(),
                    badge: None,
                    enabled: true,
                },
                action: Action::Edit(crate::ui::InputKind::SubtitleUrl),
            },
            Item {
                card: UiCard {
                    title: "字幕提前".into(),
                    subtitle: "提前 500 ms".into(),
                    badge: None,
                    enabled: true,
                },
                action: Action::SubtitleOffset(-500),
            },
            Item {
                card: UiCard {
                    title: "字幕延后".into(),
                    subtitle: "延后 500 ms".into(),
                    badge: None,
                    enabled: true,
                },
                action: Action::SubtitleOffset(500),
            },
            Item {
                card: UiCard {
                    title: "关闭字幕".into(),
                    subtitle: String::new(),
                    badge: None,
                    enabled: true,
                },
                action: Action::SubtitleOff,
            },
        ]);
        self.controls_touched = std::time::Instant::now();
        self.source_serial = self.source_serial.wrapping_add(1).max(1);
        self.subtitle = None;
        self.save_history(true);
        self.history = if !source.starts_with("__") {
            result
                .get("video_id")
                .and_then(serde_json::Value::as_str)
                .map(|id| tvbox_config::user_state::LibraryRecord {
                    source: source.clone(),
                    id: id.into(),
                    title: result
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .into(),
                    poster: String::new(),
                    position_ms: 0,
                    duration_ms: 0,
                    updated_at_ms: 0,
                })
        } else {
            None
        };
        self.resume_position_us = result
            .get("resume_ms")
            .and_then(serde_json::Value::as_u64)
            .filter(|position| *position > 0)
            .map(|position| position.saturating_mul(1000).min(i64::MAX as u64) as i64);
        let generation = self.ui.open(Page::Player, "原生播放器", controls);
        self.ui.player_status("正在打开媒体…".into());
        self.video_visible = false;
        if let Some(media) = self.media.take() {
            let _ = media.revoke_video_window();
            self.retiring_media = Some(media);
        }
        self.pending_player = Some((generation, source, result));
        self.timer(true);
        self.open_pending_player();
    }
    fn open_pending_player(&mut self) {
        if self.window.is_null() {
            return;
        }
        if self
            .retiring_media
            .as_ref()
            .is_some_and(|media| !media.is_video_window_released())
        {
            return;
        }
        self.retiring_media.take();
        let Some((generation, source, result)) = self.pending_player.take() else {
            return;
        };
        if generation != self.ui.generation() {
            return;
        }
        let Some(url) = result.get("url").and_then(serde_json::Value::as_str) else {
            self.ui.error(generation, "播放信息缺少 URL");
            return;
        };
        let parsed = match url::Url::parse(url) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.ui.error(generation, "媒体 URL 无效");
                return;
            }
        };
        let window = match unsafe { VideoWindow::acquire(self.window) } {
            Ok(window) => window,
            Err(error) => {
                self.ui
                    .error(generation, format!("视频窗口不可用: {error:?}"));
                return;
            }
        };
        let config = SessionConfig {
            autoplay: true,
            ..SessionConfig::default()
        };
        let opened = match parsed.scheme() {
            "http" | "https" => {
                let mut headers = Vec::new();
                if let Some(values) = result
                    .get("header")
                    .or_else(|| result.get("headers"))
                    .and_then(serde_json::Value::as_object)
                {
                    for (key, value) in values {
                        if let Some(value) = value.as_str() {
                            headers.push((key.clone(), value.to_string()));
                        }
                    }
                }
                let pool = tvbox_network::BufferPool::new(
                    tvbox_network::MAX_RANGE_POOL_BUFFERS,
                    tvbox_network::MAX_RANGE_BUFFER_BYTES,
                );
                PlaybackSession::open_http(
                    url.to_string(),
                    headers,
                    None,
                    pool,
                    Some(window),
                    config,
                )
            }
            "file" => match parsed.to_file_path() {
                Ok(path) => PlaybackSession::open_path(path, Some(window), config),
                Err(_) => {
                    self.ui.error(generation, "本地媒体路径无效");
                    return;
                }
            },
            _ => {
                self.ui.error(generation, "该协议尚未接入原生播放源");
                return;
            }
        };
        match opened {
            Ok(media) => {
                self.media = Some(media);
                if !source.starts_with("__") {
                    self.active_source = Some(source);
                }
                self.media_status = "准备中".into();
            }
            Err(error) => {
                self.ui
                    .error(generation, format!("打开媒体失败: {error:?}"));
                self.timer(false);
            }
        }
    }
    fn media_action(&mut self, action: MediaAction) {
        let Some(media) = &self.media else {
            return;
        };
        let command = match action {
            MediaAction::Pause => SessionCommand::Pause,
            MediaAction::Resume => SessionCommand::Resume,
            MediaAction::SeekBy(delta) => {
                let Ok(snapshot) = media.snapshot() else {
                    return;
                };
                self.video_visible = false;
                SessionCommand::Seek {
                    position_us: snapshot.position_us.saturating_add(delta).max(0),
                }
            }
            MediaAction::Stop => SessionCommand::Release,
        };
        if let Err(error) = media.command(command) {
            self.ui.player_status(format!("播放命令失败: {error:?}"));
        }
    }
    fn poll_media(&mut self) -> bool {
        self.open_pending_player();
        let mut changed = false;
        if let Some(media) = &self.media {
            let current_generation = media.snapshot().ok().map(|snapshot| snapshot.generation);
            while let Some(event) = media.try_event() {
                let event_generation = match &event {
                    SessionEvent::StateChanged { generation, .. }
                    | SessionEvent::SeekCompleted { generation, .. }
                    | SessionEvent::HdrResetRequested { generation, .. }
                    | SessionEvent::Hdr { generation, .. }
                    | SessionEvent::VideoRendered { generation, .. } => Some(*generation),
                    _ => None,
                };
                if event_generation.is_some() && event_generation != current_generation {
                    continue;
                }
                match event {
                    SessionEvent::Prepared { video, audio } => {
                        if let Some(record) = &mut self.history {
                            record.duration_ms = video
                                .as_ref()
                                .and_then(|track| track.duration_us)
                                .or_else(|| audio.as_ref().and_then(|track| track.duration_us))
                                .unwrap_or(0)
                                .max(0) as u64
                                / 1000;
                        }
                        if let Some(position_us) = self.resume_position_us.take() {
                            let _ = media.command(SessionCommand::Seek { position_us });
                        }
                        changed = true;
                    }
                    SessionEvent::StateChanged { state, .. } => {
                        self.media_status = format!("{state:?}");
                        changed = true;
                    }
                    SessionEvent::VideoRendered { .. } => {
                        if !self.video_visible {
                            self.video_visible = true;
                            changed = true;
                        }
                    }
                    SessionEvent::Hdr { decision, .. } => {
                        self.media_status = decision
                            .map(|decision| format!("{:?}", decision.mode))
                            .unwrap_or_else(|| "SDR / 检测中".into());
                        changed = true;
                    }
                    SessionEvent::Error(error) => {
                        self.video_visible = false;
                        self.media_status = format!("播放失败: {error:?}");
                        changed = true;
                    }
                    SessionEvent::Released => {
                        self.video_visible = false;
                        changed = true;
                    }
                    _ => {}
                }
            }
            if let Ok(snapshot) = media.snapshot() {
                let seconds = snapshot.position_us.max(0) / 1_000_000;
                self.ui.player_status(format!(
                    "{:02}:{:02}:{:02} · {}",
                    seconds / 3600,
                    (seconds / 60) % 60,
                    seconds % 60,
                    self.media_status
                ));
                changed = true;
            }
            if media.is_released() {
                self.media.take();
                self.video_visible = false;
            }
        }
        self.save_history(false);
        if self.media.is_none() && self.retiring_media.is_none() && self.pending_player.is_none() {
            self.timer(false);
        }
        changed
    }
    fn stop_media_for_window(&mut self) {
        self.save_history(true);
        self.pending_player = None;
        self.video_visible = false;
        self.timer(false);
        for media in [&self.media, &self.retiring_media].into_iter().flatten() {
            let _ = media.revoke_video_window();
            // A false timed wait is never mistaken for acknowledgement. Surface
            // destruction must retain its consumer until all native use ends.
            while !media.is_video_window_released() {
                media.wait_video_window_released(std::time::Duration::from_millis(100));
            }
        }
        self.media.take();
        self.retiring_media.take();
    }
    fn request(&mut self, command: runtime::Command) {
        let generation = self.ui.pending("正在加载…");
        match self
            .runtime
            .as_ref()
            .map(|runtime| runtime.submit(generation, command))
        {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                self.ui.error(generation, "任务队列忙，请稍后重试");
            }
            None => {
                self.ui.error(generation, "原生服务未启动");
            }
        }
    }
    fn dispatch(&mut self, action: Action) {
        self.controls_touched = std::time::Instant::now();
        match action {
            Action::SubtitleUrl(url) => self.request(runtime::Command::Subtitle {
                url,
                headers: serde_json::json!({}),
            }),
            Action::SubtitleOffset(delta) => {
                self.subtitle_offset = self.subtitle_offset.saturating_add(delta);
            }
            Action::SubtitleOff => {
                self.subtitle = None;
            }
            Action::Media(action) => self.media_action(action),
            Action::Edit(kind) => self.ui.begin_input(kind),
            Action::Type(character) => self.ui.type_text(character),
            Action::Erase => self.ui.erase_text(),
            Action::Commit => {
                if let Some(action) = self.ui.commit_text() {
                    self.dispatch(action);
                }
            }
            Action::Subscription(url) => self.request(runtime::Command::Subscription { url }),
            Action::WebDavSetting { field, value } => {
                self.request(runtime::Command::WebDavSetting { field, value })
            }
            Action::Open(page) => {
                let command = match page {
                    Page::Search => {
                        self.ui.begin_input(crate::ui::InputKind::Search);
                        return;
                    }
                    Page::Live => Some(runtime::Command::Live),
                    Page::Sources => Some(runtime::Command::Sources),
                    Page::Catalog => self
                        .active_source
                        .clone()
                        .map(|source| runtime::Command::Home { source })
                        .or(Some(runtime::Command::Sources)),
                    Page::History => Some(runtime::Command::Library { favorites: false }),
                    Page::Favorites => Some(runtime::Command::Library { favorites: true }),
                    Page::Settings => Some(runtime::Command::Settings),
                    Page::WebDav => Some(runtime::Command::WebDav {
                        directory: String::new(),
                    }),
                    _ => None,
                };
                self.ui.open(page, "TVBox", Vec::new());
                if let Some(command) = command {
                    self.request(command);
                } else {
                    self.ui
                        .error(self.ui.generation(), "该页面的数据入口仍需接入");
                }
            }
            Action::LoadHome(source) => {
                self.active_source = Some(source.clone());
                self.ui.open(Page::Catalog, "分类与推荐", Vec::new());
                self.request(runtime::Command::Home { source });
            }
            Action::Category { source, id, page } => {
                self.ui.open(Page::Catalog, "影视目录", Vec::new());
                self.request(runtime::Command::Catalog { source, id, page });
            }
            Action::Detail { source, id } => {
                self.ui.open(Page::Detail, "播放列表", Vec::new());
                self.request(runtime::Command::Detail { source, id });
            }
            Action::Play {
                source,
                flag,
                id,
                video_id,
                title,
            } => {
                self.request(runtime::Command::Play {
                    source,
                    flag,
                    id,
                    video_id,
                    title: title.to_string(),
                });
            }
            Action::BrowseDav(directory) => {
                self.ui.open(Page::WebDav, "WebDAV", Vec::new());
                self.request(runtime::Command::WebDav { directory });
            }
            Action::DavMedia { url, title } => {
                self.request(runtime::Command::DavMedia { url, title })
            }
            Action::Search(keyword) => self.request(runtime::Command::SearchAll { keyword }),
            Action::Setting { key, value } => {
                self.request(runtime::Command::Setting { key, value })
            }
            Action::Refresh => {
                if let Some(source) = self.active_source.clone() {
                    self.request(runtime::Command::Home { source });
                }
            }
            Action::Favorite { source, id, title } => {
                self.request(runtime::Command::Favorite { source, id, title })
            }
        }
    }
    fn services(&mut self) -> bool {
        let mut changed = false;
        while let Some(action) = self.management.try_action() {
            use crate::management::RemoteAction;
            match action {
                RemoteAction::Subscription(url) => {
                    self.ui.open(Page::Sources, "订阅与来源", Vec::new());
                    self.request(runtime::Command::Subscription { url });
                }
                RemoteAction::LiveUrl(url) => {
                    self.ui.open(Page::Live, "直播频道", Vec::new());
                    self.request(runtime::Command::LiveUrl(url));
                }
                RemoteAction::Search(keyword) => self.dispatch(Action::Search(keyword)),
                RemoteAction::Push { url, headers } => self.prepare_player(
                    self.ui.generation(),
                    "__push".into(),
                    serde_json::json!({"url":url,"headers":headers,"parse":0}),
                ),
                RemoteAction::Key(code) => {
                    if code == 4 {
                        self.ui.back();
                        if let Some(runtime) = &self.runtime {
                            runtime.cancel(self.ui.generation());
                        }
                    } else if let Some(action) = self.ui.key(code) {
                        self.dispatch(action);
                    }
                }
                RemoteAction::Media(action) => self.media_action(action),
                RemoteAction::Open(page) => self.dispatch(Action::Open(page)),
            }
            changed = true;
        }
        loop {
            let event = self.runtime.as_ref().and_then(runtime::Runtime::try_event);
            let Some(event) = event else { break };
            if event.generation() != self.ui.generation() {
                continue;
            }
            match event {
                runtime::Event::Subtitle { track, .. } => {
                    self.subtitle = Some(track);
                    self.subtitle_serial = self.subtitle_serial.wrapping_add(1).max(1);
                    changed = true;
                }
                runtime::Event::Notice {
                    generation,
                    message,
                } => changed |= self.ui.error(generation, message),
                runtime::Event::Items {
                    generation,
                    page,
                    source,
                    title,
                    items,
                    message,
                } => {
                    if let Some(source) = source {
                        self.active_source = Some(source);
                    }
                    let message = if page == Page::Settings {
                        let (address, code) = self.management.credentials();
                        match address {
                            Some(address) => {
                                format!("{message}\n本地管理 http://{address} · 访问码 {code}")
                            }
                            None => format!("{message}\n本地管理端口不可用"),
                        }
                    } else {
                        message
                    };
                    changed |= self.ui.show(generation, page, title, items, message);
                }
                runtime::Event::Error {
                    generation,
                    message,
                } => changed |= self.ui.error(generation, message),
                runtime::Event::Player {
                    generation,
                    source,
                    result,
                } => {
                    self.prepare_player(generation, source, result);
                    changed = true;
                }
            }
        }
        changed
    }
    fn redraw(&self, wait: bool) {
        if self.window.is_null() {
            return;
        }
        let snapshot = self.shell.snapshot();
        let mut scene = (*self.ui.scene()).clone();
        self.management
            .update_status(format!("{:?}", self.ui.page()), self.media_status.clone());
        scene.overlay = self.video_visible;
        scene.controls_visible = !scene.overlay
            || self.controls_touched.elapsed() < std::time::Duration::from_secs(5)
            || self.ui.page() != &Page::Player;
        let mut target = unsafe { WindowReference::acquire(self.window, Arc::new(scene)) };
        if let Some(media) = &self.media {
            if let Ok(snapshot) = media.snapshot() {
                target.media_generation = snapshot.generation;
                target.position_ms = snapshot.position_us.max(0) as u64 / 1000;
            }
        }
        target.subtitle = self.subtitle.clone();
        target.subtitle_offset = self.subtitle_offset;
        target.source_id = self.source_serial;
        target.track_id = self.subtitle_serial;
        self.renderer.submit(target, snapshot, wait);
    }
}

unsafe fn state<'a>(activity: *mut NativeActivity) -> Option<&'a mut ActivityState> {
    // Only called by NativeActivity's serialized main-thread callbacks.
    unsafe { activity.as_mut()?.instance.cast::<ActivityState>().as_mut() }
}

unsafe extern "C" fn on_start(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_STARTED);
    }
}
unsafe extern "C" fn on_resume(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_RESUMED);
        state.redraw(false);
    }
}
unsafe extern "C" fn on_pause(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_PAUSED);
        if let Some(media) = &state.media {
            let _ = media.command(SessionCommand::Pause);
        }
    }
}
unsafe extern "C" fn on_stop(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_STOPPED);
    }
}
unsafe extern "C" fn on_focus(activity: *mut NativeActivity, focus: c_int) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.focus(focus != 0);
        state.redraw(false);
    }
}
unsafe extern "C" fn on_destroy(activity: *mut NativeActivity) {
    let Some(activity) = (unsafe { activity.as_mut() }) else {
        return;
    };
    let instance = std::mem::replace(&mut activity.instance, std::ptr::null_mut());
    if !instance.is_null() {
        let mut state = unsafe { Box::from_raw(instance.cast::<ActivityState>()) };
        state.stop_media_for_window();
        if !state.input_queue.is_null() {
            unsafe { AInputQueue_detachLooper(state.input_queue) };
            state.input_queue = std::ptr::null_mut();
        }
        if let Some(server) = state.local_server.take() {
            // HTTP handlers use only the inbox, not Activity pointers. Finish
            // their bounded socket operations on a cleanup owner, not UI callbacks.
            let _ = std::thread::Builder::new()
                .name("tvbox-local-stop".into())
                .spawn(move || drop(server));
        }
        if let Some(runtime) = state.runtime.take() {
            drop(runtime);
        }
        let looper = unsafe { ALooper_forThread() };
        if !looper.is_null() {
            unsafe { ALooper_removeFd(looper, state.services_fd.as_raw_fd()) };
            unsafe { ALooper_removeFd(looper, state.timer_fd.as_raw_fd()) };
        }
        state.window = std::ptr::null_mut();
        // Join the render owner before the activity's state is destroyed.
        drop(state);
    }
}
unsafe extern "C" fn on_window_created(activity: *mut NativeActivity, window: *mut c_void) {
    if window.is_null() {
        return;
    }
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    state.renderer.flush();
    state.window = window;
    // The GPU UI only produces a child layer; leave primary video geometry alone.
    state.shell.surface_created(
        window as usize,
        unsafe { ANativeWindow_getWidth(window) },
        unsafe { ANativeWindow_getHeight(window) },
    );
    state.open_pending_player();
    state.redraw(false);
}
unsafe extern "C" fn on_window_resized(activity: *mut NativeActivity, window: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if window.is_null() || state.window != window {
        return;
    }
    state.shell.surface_resized(
        window as usize,
        unsafe { ANativeWindow_getWidth(window) },
        unsafe { ANativeWindow_getHeight(window) },
    );
    state.redraw(false);
}
unsafe extern "C" fn on_window_redraw(activity: *mut NativeActivity, window: *mut c_void) {
    if let Some(state) = unsafe { state(activity) } {
        if !window.is_null() && state.window == window {
            state.redraw(true);
        }
    }
}
unsafe extern "C" fn on_window_destroyed(activity: *mut NativeActivity, window: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if state.window != window {
        return;
    }
    state.stop_media_for_window();
    state.window = std::ptr::null_mut();
    state.renderer.flush();
    state.shell.surface_destroyed(window as usize);
}

unsafe extern "C" fn on_media_timer(_: i32, _: i32, data: *mut c_void) -> i32 {
    let Some(state) = (unsafe { data.cast::<ActivityState>().as_mut() }) else {
        return 0;
    };
    let mut count = [0u8; 8];
    while unsafe {
        read(
            state.timer_fd.as_raw_fd(),
            count.as_mut_ptr().cast(),
            count.len(),
        )
    } > 0
    {}
    if state.poll_media() {
        state.redraw(false);
    }
    1
}

unsafe extern "C" fn on_services_event(_: i32, _: i32, data: *mut c_void) -> i32 {
    let Some(state) = (unsafe { data.cast::<ActivityState>().as_mut() }) else {
        return 0;
    };
    let mut count = [0u8; 8];
    while unsafe {
        read(
            state.services_fd.as_raw_fd(),
            count.as_mut_ptr().cast(),
            count.len(),
        )
    } > 0
    {}
    if state.services() {
        state.redraw(false);
    }
    1
}

unsafe extern "C" fn on_input(_: c_int, _: c_int, data: *mut c_void) -> c_int {
    let Some(state) = (unsafe { data.cast::<ActivityState>().as_mut() }) else {
        return 0;
    };
    if state.input_queue.is_null() {
        return 0;
    }
    let mut redraw = false;
    loop {
        let mut event = std::ptr::null_mut();
        if unsafe { AInputQueue_getEvent(state.input_queue, &mut event) } < 0 || event.is_null() {
            break;
        }
        if unsafe { AInputQueue_preDispatchEvent(state.input_queue, event) } != 0 {
            continue;
        }
        let input_type = unsafe { AInputEvent_getType(event) };
        let (action, code, meta, _x, _y) = match input_type {
            1 => unsafe {
                (
                    AKeyEvent_getAction(event),
                    AKeyEvent_getKeyCode(event),
                    AKeyEvent_getMetaState(event),
                    0.0,
                    0.0,
                )
            },
            2 => {
                let action = unsafe { AMotionEvent_getAction(event) };
                let count = unsafe { AMotionEvent_getPointerCount(event) };
                let raw_index = ((action & 0xff00) >> 8) as usize;
                let index = if raw_index < count { raw_index } else { 0 };
                if count == 0 {
                    (
                        action,
                        0,
                        unsafe { AMotionEvent_getMetaState(event) },
                        0.0,
                        0.0,
                    )
                } else {
                    unsafe {
                        (
                            action,
                            AMotionEvent_getPointerId(event, index),
                            AMotionEvent_getMetaState(event),
                            AMotionEvent_getX(event, index),
                            AMotionEvent_getY(event, index),
                        )
                    }
                }
            }
            _ => (0, 0, 0, 0.0, 0.0),
        };
        let handled = if input_type == 1
            && action == 0
            && state.shell.snapshot().lifecycle == shell::TVBOX_SHELL_LIFECYCLE_RESUMED
            && state.shell.snapshot().has_focus != 0
        {
            if code == 4 {
                let consumed = state.ui.back();
                if consumed {
                    if let Some(runtime) = &state.runtime {
                        runtime.cancel(state.ui.generation());
                    }
                }
                i32::from(consumed)
            } else if matches!(code, 19..=23 | 66) {
                state.controls_touched = std::time::Instant::now();
                if let Some(command) = state.ui.key(code) {
                    state.dispatch(command);
                }
                1
            } else if state.ui.editing() {
                if code == 67 {
                    state.ui.erase_text();
                    1
                } else {
                    let character = match code {
                        29..=54 => {
                            let byte = if meta & 1 != 0 { b'A' } else { b'a' };
                            Some((byte + (code - 29) as u8) as char)
                        }
                        7..=16 => Some((b'0' + (code - 7) as u8) as char),
                        62 => Some(' '),
                        56 => Some('.'),
                        55 => Some(','),
                        76 => Some('/'),
                        69 => Some('-'),
                        70 => Some('='),
                        77 => Some('@'),
                        81 => Some('+'),
                        _ => None,
                    };
                    if let Some(character) = character {
                        state.ui.type_text(character);
                        1
                    } else {
                        0
                    }
                }
            } else {
                0
            }
        } else {
            0
        };
        redraw |= handled != 0;
        unsafe { AInputQueue_finishEvent(state.input_queue, event, handled) };
    }
    if redraw {
        state.redraw(false);
    }
    1
}
unsafe extern "C" fn on_queue_created(activity: *mut NativeActivity, queue: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if queue.is_null() {
        return;
    }
    if !state.input_queue.is_null() {
        unsafe { AInputQueue_detachLooper(state.input_queue) };
    }
    state.input_queue = queue;
    let looper = unsafe { ALooper_forThread() };
    if !looper.is_null() {
        unsafe {
            AInputQueue_attachLooper(
                queue,
                looper,
                0x54564253,
                Some(on_input),
                (state as *mut ActivityState).cast(),
            );
        }
    }
}
unsafe extern "C" fn on_queue_destroyed(activity: *mut NativeActivity, queue: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if !queue.is_null() && state.input_queue == queue {
        unsafe { AInputQueue_detachLooper(queue) };
        state.input_queue = std::ptr::null_mut();
    }
}
unsafe extern "C" fn on_content_rect(activity: *mut NativeActivity, _: *const Rect) {
    if let Some(state) = unsafe { state(activity) } {
        state.redraw(false);
    }
}
unsafe extern "C" fn on_configuration(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.redraw(false);
    }
}
unsafe extern "C" fn on_low_memory(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.renderer.flush();
    }
}

#[link(name = "c")]
extern "C" {
    fn malloc(size: usize) -> *mut c_void;
}

unsafe extern "C" fn on_save(activity: *mut NativeActivity, out_size: *mut usize) -> *mut c_void {
    if out_size.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { *out_size = 0 };
    let Some(state) = (unsafe { state(activity) }) else {
        return std::ptr::null_mut();
    };
    let bytes = state.shell.save_navigation();
    // Android requires malloc here; it frees the returned memory using libc.
    let allocation = unsafe { malloc(bytes.len()) };
    if allocation.is_null() {
        return allocation;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), allocation.cast::<u8>(), bytes.len());
        *out_size = bytes.len();
    }
    allocation
}

/// # Safety
#[repr(C)]
struct DlInfo {
    dli_fname: *const std::ffi::c_char,
    dli_fbase: *mut c_void,
    dli_sname: *const std::ffi::c_char,
    dli_saddr: *mut c_void,
}

#[link(name = "dl")]
extern "C" {
    fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
}

fn provision_python_runtime(
    activity_ref: &NativeActivity,
    directory: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let mut info = DlInfo {
        dli_fname: std::ptr::null(),
        dli_fbase: std::ptr::null_mut(),
        dli_sname: std::ptr::null(),
        dli_saddr: std::ptr::null_mut(),
    };
    let ok = unsafe { dladdr(ANativeActivity_onCreate as *const c_void, &mut info) };
    if ok == 0 || info.dli_fname.is_null() {
        return None;
    }
    let self_path = std::path::PathBuf::from(
        unsafe { CStr::from_ptr(info.dli_fname) }
            .to_string_lossy()
            .into_owned(),
    );
    let worker = self_path.parent()?.join("libtvbox_python_worker.so");
    if !worker.is_file() {
        return None;
    }
    if !activity_ref.asset_manager.is_null() {
        let sdk_dir = directory.join("rust-python").join("python-sdk");
        let zip_path = sdk_dir.join("python311.zip");
        let asset = unsafe {
            AAssetManager_open(
                activity_ref.asset_manager,
                b"python-sdk/python311.zip\0".as_ptr().cast(),
                1, // AASSET_MODE_STREAMING
            )
        };
        if !asset.is_null() {
            let expected = unsafe { AAsset_getLength64(asset) };
            let up_to_date = expected > 0
                && std::fs::metadata(&zip_path)
                    .map(|m| m.is_file() && m.len() == expected as u64)
                    .unwrap_or(false);
            if !up_to_date && expected > 0 && std::fs::create_dir_all(&sdk_dir).is_ok() {
                let tmp = sdk_dir.join("python311.zip.tmp");
                let extracted = (|| -> std::io::Result<()> {
                    use std::io::Write;
                    let mut file = std::fs::File::create(&tmp)?;
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut total = 0u64;
                    loop {
                        let n = unsafe { AAsset_read(asset, buf.as_mut_ptr().cast(), buf.len()) };
                        if n < 0 {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::Other,
                                "AAsset_read failed",
                            ));
                        }
                        if n == 0 {
                            break;
                        }
                        file.write_all(&buf[..n as usize])?;
                        total += n as u64;
                    }
                    file.sync_all()?;
                    if total != expected as u64 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "truncated python311.zip asset",
                        ));
                    }
                    Ok(())
                })();
                if extracted.is_ok() {
                    let _ = std::fs::rename(&tmp, &zip_path);
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            unsafe { AAsset_close(asset) };
        }
    }
    Some(worker)
}

/// Called only by Android's NativeActivity framework with its valid callback
/// table. This entry owns `activity.instance` until `onDestroy`, on the main thread.
#[no_mangle]
pub(crate) unsafe extern "C" fn ANativeActivity_onCreate(
    activity: *mut NativeActivity,
    saved: *mut c_void,
    saved_size: usize,
) {
    let Some(activity_ref) = (unsafe { activity.as_mut() }) else {
        return;
    };
    let Some(callbacks) = (unsafe { activity_ref.callbacks.as_mut() }) else {
        return;
    };
    let Ok(renderer) = RenderWorker::new() else {
        unsafe { ANativeActivity_finish(activity) };
        return;
    };
    let mut shell = shell::ShellState::create();
    if !saved.is_null() && saved_size == 16 {
        shell.restore_navigation(unsafe {
            std::slice::from_raw_parts(saved.cast::<u8>(), saved_size)
        });
    }
    let descriptor = unsafe { eventfd(0, 0x80800) };
    if descriptor < 0 {
        unsafe { ANativeActivity_finish(activity) };
        return;
    }
    let services_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(descriptor) });
    let timer = unsafe { timerfd_create(1, 0x80800) };
    if timer < 0 {
        unsafe { ANativeActivity_finish(activity) };
        return;
    }
    let timer_fd = unsafe { OwnedFd::from_raw_fd(timer) };
    let wake_fd = Arc::clone(&services_fd);
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let value = 1u64.to_ne_bytes();
        unsafe { write(wake_fd.as_raw_fd(), value.as_ptr().cast(), value.len()) };
    });
    let management = match crate::management::ManagementBridge::new(Arc::clone(&wake)) {
        Ok(bridge) => bridge,
        Err(_) => {
            unsafe { ANativeActivity_finish(activity) };
            return;
        }
    };
    let local_server = management.start().ok();
    let runtime = if !activity_ref.internal_data_path.is_null() {
        let directory = std::path::PathBuf::from(
            unsafe { CStr::from_ptr(activity_ref.internal_data_path) }
                .to_string_lossy()
                .into_owned(),
        );
        let platform = (|| -> Result<tvbox_compat::JarPlatform, String> {
            let vm = Arc::new(
                unsafe { jni::JavaVM::from_raw(activity_ref.vm.cast()) }
                    .map_err(|error| error.to_string())?,
            );
            let mut env = unsafe { jni::JNIEnv::from_raw(activity_ref.env.cast()) }
                .map_err(|error| error.to_string())?;
            let activity = unsafe { jni::objects::JObject::from_raw(activity_ref.clazz.cast()) };
            tvbox_compat::JarPlatform::new(
                vm,
                &mut env,
                &activity,
                directory.join("rust-dex-cache"),
                Vec::new(),
            )
            .map_err(|error| error.to_string())
        })()
        .ok();
        let python_interpreter = provision_python_runtime(activity_ref, &directory);
        runtime::Runtime::with_android_platform(directory, wake, platform, python_interpreter).ok()
    } else {
        None
    };
    let mut ui = UiController::new();
    if runtime.is_none() {
        ui.error(ui.generation(), "原生应用存储或服务初始化失败");
    }
    activity_ref.instance = Box::into_raw(Box::new(ActivityState {
        shell,
        ui,
        runtime,
        management,
        local_server,
        services_fd,
        timer_fd,
        media: None,
        retiring_media: None,
        pending_player: None,
        video_visible: false,
        media_status: String::new(),
        history: None,
        history_saved_at: std::time::Instant::now(),
        resume_position_us: None,
        subtitle: None,
        subtitle_offset: 0,
        source_serial: 0,
        subtitle_serial: 0,
        controls_touched: std::time::Instant::now(),
        active_source: None,
        renderer,
        window: std::ptr::null_mut(),
        input_queue: std::ptr::null_mut(),
    }))
    .cast();
    let looper = unsafe { ALooper_forThread() };
    if !looper.is_null() {
        let state = unsafe { activity_ref.instance.cast::<ActivityState>().as_ref() }.unwrap();
        unsafe {
            ALooper_addFd(
                looper,
                state.timer_fd.as_raw_fd(),
                0x54564255,
                1,
                Some(on_media_timer),
                activity_ref.instance,
            )
        };
        unsafe {
            ALooper_addFd(
                looper,
                state.services_fd.as_raw_fd(),
                0x54564254,
                1,
                Some(on_services_event),
                activity_ref.instance,
            )
        };
    }
    *callbacks = NativeActivityCallbacks {
        on_start: Some(on_start),
        on_resume: Some(on_resume),
        on_save_instance_state: Some(on_save),
        on_pause: Some(on_pause),
        on_stop: Some(on_stop),
        on_destroy: Some(on_destroy),
        on_window_focus_changed: Some(on_focus),
        on_native_window_created: Some(on_window_created),
        on_native_window_resized: Some(on_window_resized),
        on_native_window_redraw_needed: Some(on_window_redraw),
        on_native_window_destroyed: Some(on_window_destroyed),
        on_input_queue_created: Some(on_queue_created),
        on_input_queue_destroyed: Some(on_queue_destroyed),
        on_content_rect_changed: Some(on_content_rect),
        on_configuration_changed: Some(on_configuration),
        on_low_memory: Some(on_low_memory),
    };
}
