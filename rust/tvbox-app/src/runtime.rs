//! Bounded native application service owner. UI/native callbacks submit commands;
//! all disk/network/crawler operations run on the Rust service thread or QuickJS
//! owners. Results carry the UI generation and never touch Android objects.

use crate::api_source::{ApiOperation, ApiSource};
use crate::dom_host::DomHost;
use crate::host::NetworkStorageHost;
use crate::ui::{self, Item, Page};
use crate::ui_scene::UiCard;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use tvbox_compat::jar::{
    JarArtifact, JarCache, JarCall, JarOutput, JarPlatform, JarPool, JarReference, JarSource,
};
use tvbox_compat::{
    CancellationToken, Engine, QuickJsEntry, QuickJsForeground, QuickJsHost, QuickJsMethod,
    QuickJsOutput, QuickJsPool, QuickJsSource,
};
use tvbox_config::model::Subscription;
use tvbox_config::store::JsonStore;
use tvbox_config::user_state::UserStateStore;
use tvbox_network::{NetworkClient, Request, ReqwestTransport, Transport};

const COMMAND_CAPACITY: usize = 8;
const EVENT_CAPACITY: usize = 8;
#[derive(Clone, Debug)]
pub enum Command {
    Subscription {
        url: String,
    },
    Subtitle {
        url: String,
        headers: Value,
    },
    Live,
    LiveUrl(String),
    Sources,
    Home {
        source: String,
    },
    Catalog {
        source: String,
        id: String,
        page: u32,
    },
    Detail {
        source: String,
        id: String,
    },
    SearchAll {
        keyword: String,
    },
    Search {
        source: String,
        keyword: String,
    },
    Play {
        source: String,
        flag: String,
        id: String,
        video_id: String,
        title: String,
    },
    History(tvbox_config::user_state::LibraryRecord),
    Library {
        favorites: bool,
    },
    Settings,
    Setting {
        key: String,
        value: Value,
    },
    WebDavSetting {
        field: String,
        value: String,
    },
    Favorite {
        source: String,
        id: String,
        title: String,
    },
    DavMedia {
        url: String,
        title: String,
    },
    WebDav {
        directory: String,
    },
}
impl Command {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::Subtitle { url, headers } => url.capacity() + crate::footprint::json(headers),
            Self::Subscription { url } | Self::LiveUrl(url) => url.capacity(),
            Self::Home { source } => source.capacity(),
            Self::Catalog { source, id, .. } | Self::Detail { source, id } => {
                source.capacity() + id.capacity()
            }
            Self::SearchAll { keyword } => keyword.capacity(),
            Self::Search { source, keyword } => source.capacity() + keyword.capacity(),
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
                    + title.capacity()
            }
            Self::History(record) => {
                record.source.capacity()
                    + record.id.capacity()
                    + record.title.capacity()
                    + record.poster.capacity()
            }
            Self::Setting { key, value } => {
                key.capacity().saturating_add(crate::footprint::json(value))
            }
            Self::WebDavSetting { field, value } => field.capacity() + value.capacity(),
            Self::Favorite { source, id, title } => {
                source.capacity() + id.capacity() + title.capacity()
            }
            Self::DavMedia { url, title } => url.capacity() + title.capacity(),
            Self::WebDav { directory } => directory.capacity(),
            _ => 0,
        })
    }
}
#[derive(Clone, Debug)]
pub enum Event {
    Subtitle {
        generation: u64,
        track: crate::subtitle::SubtitleHandle,
    },
    Notice {
        generation: u64,
        message: String,
    },
    Items {
        generation: u64,
        page: Page,
        source: Option<String>,
        title: String,
        items: Vec<Item>,
        message: String,
    },
    Player {
        generation: u64,
        source: String,
        result: Value,
    },
    Error {
        generation: u64,
        message: String,
    },
}
impl Event {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::Subtitle { track, .. } => track.retained_bytes(),
            Self::Notice { message, .. } | Self::Error { message, .. } => message.capacity(),
            Self::Player { source, result, .. } => source
                .capacity()
                .saturating_add(crate::footprint::json(result)),
            Self::Items {
                source,
                title,
                items,
                message,
                ..
            } => source
                .as_ref()
                .map(String::capacity)
                .unwrap_or(0)
                .saturating_add(title.capacity())
                .saturating_add(message.capacity())
                .saturating_add(items.capacity() * std::mem::size_of::<Item>())
                .saturating_add(
                    items
                        .iter()
                        .map(Item::retained_bytes)
                        .fold(0usize, usize::saturating_add),
                ),
        })
    }
    pub fn generation(&self) -> u64 {
        match self {
            Self::Subtitle { generation, .. }
            | Self::Notice { generation, .. }
            | Self::Items { generation, .. }
            | Self::Player { generation, .. }
            | Self::Error { generation, .. } => *generation,
        }
    }
}
#[derive(Debug)]
pub enum SubmitError {
    Busy,
    Closed,
}
struct Job {
    generation: u64,
    command: Command,
    cancellation: CancellationToken,
    _bytes: tvbox_compat::resources::BytePermit,
}
struct BufferedEvent {
    event: Event,
    _bytes: tvbox_compat::resources::BytePermit,
}
struct Shared {
    stop: AtomicBool,
    generation: AtomicU64,
    active: Mutex<Option<CancellationToken>>,
    events: Mutex<VecDeque<BufferedEvent>>,
    command_bytes: tvbox_compat::resources::ByteBudget,
    event_bytes: tvbox_compat::resources::ByteBudget,
    wake: Arc<dyn Fn() + Send + Sync>,
}
pub struct Runtime {
    sender: Option<SyncSender<Job>>,
    shared: Arc<Shared>,
    proxy: crate::proxy::ProxyBridge,
}
impl Runtime {
    pub fn new(directory: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        Self::with_jar_platform(directory, wake, None)
    }
    pub fn with_jar_platform(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
    ) -> std::io::Result<Self> {
        Self::with_android_platform(directory, wake, platform, None)
    }
    pub fn with_android_platform(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        default_python_interpreter: Option<PathBuf>,
    ) -> std::io::Result<Self> {
        Self::with_native_platform_and_python(
            directory,
            wake,
            platform,
            crate::proxy::ProxyBridge::new()?,
            default_python_interpreter,
        )
    }
    pub fn with_native_platform(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        proxy: crate::proxy::ProxyBridge,
    ) -> std::io::Result<Self> {
        Self::with_native_platform_and_python(directory, wake, platform, proxy, None)
    }
    fn with_native_platform_and_python(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        proxy: crate::proxy::ProxyBridge,
        default_python_interpreter: Option<PathBuf>,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = sync_channel::<Job>(COMMAND_CAPACITY);
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            generation: AtomicU64::new(1),
            active: Mutex::new(None),
            events: Mutex::new(VecDeque::with_capacity(EVENT_CAPACITY)),
            command_bytes: tvbox_compat::resources::ByteBudget::new(8 * 1024 * 1024),
            event_bytes: tvbox_compat::resources::ByteBudget::new(16 * 1024 * 1024),
            wake,
        });
        let worker = Arc::clone(&shared);
        let worker_proxy = proxy.clone();
        thread::Builder::new()
            .name("tvbox-native-services".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut backend = match Backend::new(
                    &directory,
                    platform,
                    worker_proxy,
                    default_python_interpreter,
                ) {
                    Ok(backend) => backend,
                    Err(error) => {
                        publish(
                            &worker,
                            Event::Error {
                                generation: 1,
                                message: error,
                            },
                        );
                        return;
                    }
                };
                while let Ok(job) = receiver.recv() {
                    if worker.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let auxiliary = matches!(job.command, Command::History(_));
                    let ready = {
                        let _guard = worker.active.lock().unwrap_or_else(|p| p.into_inner());
                        !worker.stop.load(Ordering::Acquire)
                            && (auxiliary
                                || worker.generation.load(Ordering::Acquire) == job.generation)
                            && !job.cancellation.is_cancelled()
                    };
                    if !ready {
                        continue;
                    }
                    let result = backend.run(job.generation, job.command, &job.cancellation);
                    if auxiliary {
                        continue;
                    }
                    let _guard = worker.active.lock().unwrap_or_else(|p| p.into_inner());
                    if job.cancellation.is_cancelled()
                        || worker.generation.load(Ordering::Acquire) != job.generation
                    {
                        continue;
                    }
                    let event = match result {
                        Ok(event) => event,
                        Err(message) => Event::Error {
                            generation: job.generation,
                            message,
                        },
                    };
                    publish(&worker, event);
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            shared,
            proxy,
        })
    }
    /// New UI work cancels older work before it can publish results. Admission is
    /// nonblocking; a full queue returns Busy rather than blocking remote input.
    pub fn submit(&self, generation: u64, command: Command) -> Result<(), SubmitError> {
        let sender = self.sender.as_ref().ok_or(SubmitError::Closed)?;
        let cancellation = CancellationToken::new();
        let bytes = self
            .shared
            .command_bytes
            .try_acquire(command.retained_bytes())
            .map_err(|_| SubmitError::Busy)?;
        let mut active = match self.shared.active.try_lock() {
            Ok(active) => active,
            Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(SubmitError::Busy),
        };
        match sender.try_send(Job {
            generation,
            command,
            cancellation: cancellation.clone(),
            _bytes: bytes,
        }) {
            Ok(()) => {
                if let Some(previous) = active.replace(cancellation) {
                    previous.cancel();
                }
                self.shared.generation.store(generation, Ordering::Release);
                Ok(())
            }
            Err(TrySendError::Full(_)) => Err(SubmitError::Busy),
            Err(TrySendError::Disconnected(_)) => Err(SubmitError::Closed),
        }
    }
    pub fn record_history(
        &self,
        generation: u64,
        record: tvbox_config::user_state::LibraryRecord,
    ) -> Result<(), SubmitError> {
        let sender = self.sender.as_ref().ok_or(SubmitError::Closed)?;
        let command = Command::History(record);
        let bytes = self
            .shared
            .command_bytes
            .try_acquire(command.retained_bytes())
            .map_err(|_| SubmitError::Busy)?;
        sender
            .try_send(Job {
                generation,
                command,
                cancellation: CancellationToken::new(),
                _bytes: bytes,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => SubmitError::Busy,
                TrySendError::Disconnected(_) => SubmitError::Closed,
            })
    }
    pub fn cancel(&self, generation: u64) {
        self.shared.generation.store(generation, Ordering::Release);
        if let Some(token) = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            token.cancel();
        }
    }
    pub fn try_event(&self) -> Option<Event> {
        self.shared
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .map(|buffered| buffered.event)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.proxy.close();
        self.shared.stop.store(true, Ordering::Release);
        self.cancel(u64::MAX);
        self.sender.take();
    }
}
fn publish(shared: &Shared, event: Event) {
    if shared.stop.load(Ordering::Acquire) {
        return;
    }
    let mut events = shared.events.lock().unwrap_or_else(|p| p.into_inner());
    if events.len() == EVENT_CAPACITY {
        events.pop_front();
    }
    let mut event = event;
    let size = event.retained_bytes();
    let bytes = loop {
        if let Ok(permit) = shared.event_bytes.try_acquire(size) {
            break Some(permit);
        }
        if events.pop_front().is_none() {
            break None;
        }
    };
    let permit = if let Some(permit) = bytes {
        permit
    } else {
        event = Event::Error {
            generation: event.generation(),
            message: "应用结果超过内存预算".into(),
        };
        match shared.event_bytes.try_acquire(event.retained_bytes()) {
            Ok(permit) => permit,
            Err(_) => return,
        }
    };
    events.push_back(BufferedEvent {
        event,
        _bytes: permit,
    });
    drop(events);
    (shared.wake)();
}
fn network_token(token: &CancellationToken) -> tvbox_network::CancellationToken {
    let token = token.clone();
    tvbox_network::CancellationToken::with_observer(move || token.is_cancelled())
}
fn item(title: impl Into<String>, subtitle: impl Into<String>, action: ui::Action) -> Item {
    Item {
        card: UiCard {
            title: title.into().chars().take(256).collect(),
            subtitle: subtitle.into().chars().take(128).collect(),
            badge: None,
            enabled: true,
        },
        action,
    }
}

enum Scripts {
    Pool(Arc<QuickJsPool>),
    Foreground(QuickJsForeground),
}
impl Scripts {
    fn capacity(&self) -> usize {
        match self {
            Self::Pool(pool) => pool.worker_count() * tvbox_compat::MAX_QUICKJS_CONTEXTS_PER_WORKER,
            Self::Foreground(_) => tvbox_compat::MAX_QUICKJS_CONTEXTS_PER_WORKER,
        }
    }
    fn unload(&mut self, id: &str, token: CancellationToken) -> Result<(), String> {
        match self {
            Self::Pool(pool) => pool.unload(id, token).and_then(|task| task.wait()),
            Self::Foreground(owner) => owner.unload(id, token),
        }
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
    fn load(
        &mut self,
        id: &str,
        source: QuickJsSource,
        token: CancellationToken,
    ) -> Result<(), String> {
        match self {
            Self::Pool(pool) => pool.load(id, source, token).and_then(|task| task.wait()),
            Self::Foreground(owner) => owner.load(id, source, token),
        }
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
    fn call(
        &mut self,
        id: &str,
        method: QuickJsMethod,
        token: CancellationToken,
    ) -> Result<QuickJsOutput, tvbox_compat::QuickJsError> {
        match self {
            Self::Pool(pool) => pool.call(id, method, token).and_then(|task| task.wait()),
            Self::Foreground(owner) => owner.call(id, method, token),
        }
    }
}
fn js_json(output: QuickJsOutput) -> Result<Value, String> {
    match output {
        QuickJsOutput::Json(Value::String(text)) => {
            serde_json::from_str(&text).map_err(|error| error.to_string())
        }
        QuickJsOutput::Json(value) => Ok(value),
        QuickJsOutput::Undefined => Err("JS 来源未返回数据".into()),
    }
}

struct Backend {
    configuration: JsonStore,
    user: UserStateStore,
    http: ReqwestTransport,
    subscription: Option<Arc<Subscription>>,
    apis: HashMap<String, ApiSource>,
    scripts: Option<Scripts>,
    host: Arc<dyn QuickJsHost>,
    loaded: HashSet<String>,
    modules: HashMap<String, QuickJsSource>,
    jar_platform: Option<JarPlatform>,
    jars: Option<Arc<JarPool>>,
    jar_cache: JarCache,
    jar_sources: HashMap<String, JarSource>,
    directory: PathBuf,
    default_python_interpreter: Option<PathBuf>,
    python: Option<tvbox_compat::PythonUdsPool>,
    python_sources: HashSet<String>,
    jar_artifacts: HashMap<String, JarArtifact>,
    proxy: crate::proxy::ProxyBridge,
}
impl Backend {
    fn new(
        directory: &Path,
        platform: Option<JarPlatform>,
        proxy: crate::proxy::ProxyBridge,
        default_python_interpreter: Option<PathBuf>,
    ) -> Result<Self, String> {
        let configuration = JsonStore::open(
            directory,
            "rust-runtime.json",
            tvbox_config::store::MAX_STORE_BYTES,
        )
        .map_err(|error| error.to_string())?;
        let user = UserStateStore::open(directory).map_err(|error| error.to_string())?;
        let http = ReqwestTransport::new().map_err(|error| error.to_string())?;
        let host: Arc<dyn QuickJsHost> =
            Arc::new(tvbox_compat::crypto_host::CryptoHost::new(DomHost::new(
                NetworkStorageHost::with_http(directory, None, http.clone())
                    .map_err(|error| error.to_string())?
                    .with_proxy(proxy.access()),
            )));
        let mut backend = Self {
            configuration,
            user,
            http,
            subscription: None,
            apis: HashMap::new(),
            scripts: None,
            host,
            loaded: HashSet::new(),
            modules: HashMap::new(),
            jar_platform: platform,
            jars: None,
            jar_cache: JarCache::new(directory.join("rust-jar-cache"))
                .map_err(|error| error.to_string())?,
            jar_sources: HashMap::new(),
            directory: directory.to_path_buf(),
            default_python_interpreter,
            python: None,
            python_sources: HashSet::new(),
            jar_artifacts: HashMap::new(),
            proxy,
        };
        if let Some(stored) = backend
            .configuration
            .read()
            .map_err(|error| error.to_string())?
        {
            let url = stored
                .get("url")
                .and_then(Value::as_str)
                .ok_or("invalid stored subscription URI")?;
            let document = stored
                .get("subscription")
                .ok_or("invalid stored subscription")?;
            let bytes = serde_json::to_vec(document).map_err(|error| error.to_string())?;
            backend.subscription = Some(Arc::new(
                Subscription::parse(url, &bytes)
                    .map_err(|error| format!("invalid subscription: {error:?}"))?,
            ));
        }
        Ok(backend)
    }
    fn ensure_scripts(&mut self) -> Result<(), String> {
        if self.scripts.is_none() {
            let cores = thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1);
            self.scripts = Some(if cores > 1 {
                Scripts::Pool(Arc::new(
                    QuickJsPool::for_cores(cores, Arc::clone(&self.host))
                        .map_err(|error| error.to_string())?,
                ))
            } else {
                Scripts::Foreground(
                    QuickJsForeground::new(Arc::clone(&self.host))
                        .map_err(|error| error.to_string())?,
                )
            });
        }
        Ok(())
    }
    fn sources(&self) -> Result<Vec<Item>, String> {
        let mut items = vec![item(
            "添加 / 切换订阅",
            "输入订阅 URL",
            ui::Action::Edit(ui::InputKind::Subscription),
        )];
        if let Some(subscription) = &self.subscription {
            items.extend(subscription.sources().map(|source| {
                item(
                    source.name(),
                    format!("类型 {}", source.kind()),
                    ui::Action::LoadHome(source.key().into()),
                )
            }));
        }
        Ok(items)
    }
    fn fetch(
        &mut self,
        source_id: &str,
        operation: ApiOperation,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        let subscription = Arc::clone(self.subscription.as_ref().ok_or("请先设置订阅")?);
        let source = subscription
            .source(source_id)
            .ok_or("来源不存在或配置无效")?;
        if matches!(source.kind(), 0 | 1 | 4) {
            if !self.apis.contains_key(source_id) {
                self.apis.insert(
                    source_id.to_string(),
                    ApiSource::with_transport(source, self.http.clone())
                        .map_err(|error| error.to_string())?,
                );
            }
            return self.apis[source_id]
                .fetch(operation, network_token(token))
                .map_err(|error| error.to_string());
        }
        if source.kind() == 3 && tvbox_compat::engine(source.api()) == Some(Engine::Jar) {
            return self.fetch_jar(source_id, &subscription, operation, token);
        }
        if source.kind() == 3 && tvbox_compat::engine(source.api()) == Some(Engine::Python) {
            return self.fetch_python(source_id, &subscription, operation, token);
        }
        if source.kind() != 3 || tvbox_compat::engine(source.api()) != Some(Engine::QuickJs) {
            return Err(
                "该来源需要尚未接入的 JAR/Pyramid 兼容宿主；配置已保留，不会伪造结果".into(),
            );
        }
        self.ensure_scripts()?;
        let method = match operation {
            ApiOperation::Home => QuickJsMethod::Home { filter: true },
            ApiOperation::HomeVideos => QuickJsMethod::HomeVod,
            ApiOperation::Category { id, page, filters } => QuickJsMethod::Category {
                tid: id,
                page: page.to_string(),
                filter: true,
                extend: filters,
            },
            ApiOperation::Detail { ids } => QuickJsMethod::Detail { ids },
            ApiOperation::Search { keyword, quick } => QuickJsMethod::Search {
                key: keyword,
                quick,
            },
            ApiOperation::Play { flag, id } => QuickJsMethod::Play {
                flag,
                id,
                vip_flags: Vec::new(),
            },
        };
        if !self.loaded.contains(source_id) {
            self.initialize_script(source_id, &subscription, token)?;
        }
        let output =
            match self
                .scripts
                .as_mut()
                .unwrap()
                .call(source_id, method.clone(), token.clone())
            {
                Err(tvbox_compat::QuickJsError::NotLoaded(_)) => {
                    self.loaded.remove(source_id);
                    self.initialize_script(source_id, &subscription, token)?;
                    self.scripts
                        .as_mut()
                        .unwrap()
                        .call(source_id, method, token.clone())
                }
                other => other,
            }
            .map_err(|error| error.to_string())?;
        match output {
            QuickJsOutput::Json(Value::String(text)) => {
                serde_json::from_str(&text).map_err(|error| error.to_string())
            }
            QuickJsOutput::Json(value) => Ok(value),
            QuickJsOutput::Undefined => Err("来源未返回数据".into()),
        }
    }
    fn fetch_python(
        &mut self,
        id: &str,
        subscription: &Subscription,
        operation: ApiOperation,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        if self.python.is_none() {
            let interpreter = self
                .user
                .setting("python_interpreter")
                .map_err(|error| error.to_string())?
                .and_then(|value| value.as_str().map(PathBuf::from))
                .or_else(|| self.default_python_interpreter.clone())
                .ok_or("Android Python 子进程解释器尚未部署")?;
            let directory = self.directory.join("rust-python");
            std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                    .map_err(|error| error.to_string())?;
            }
            let host = Arc::new(crate::python_host::NativePythonHost::new(Arc::clone(
                &self.host,
            )));
            let pool = tvbox_compat::PythonUdsPool::new(
                tvbox_compat::PythonUdsConfig {
                    interpreter,
                    app_directory: directory,
                    dependency_paths: Vec::new(),
                    workers: 2,
                },
                host,
            )
            .map_err(|error| error.to_string())?;
            self.python = Some(pool);
        }
        if !self.python_sources.contains(id) {
            let source = subscription.source(id).ok_or("Python 来源不存在")?;
            let request = Request::builder(source.api())
                .map_err(|error| error.to_string())?
                .max_response_body_bytes(tvbox_compat::MAX_PYTHON_UDS_MODULE_BYTES)
                .cancellation_token(network_token(token))
                .build()
                .map_err(|error| error.to_string())?;
            let response = NetworkClient::new(self.http.clone())
                .execute(request)
                .map_err(|error| error.to_string())?;
            if !(200..=299).contains(&response.status()) {
                return Err(format!("Python 源返回 HTTP {}", response.status()));
            }
            let code = std::str::from_utf8(response.body())
                .map_err(|_| "Python 源不是 UTF-8")?
                .to_string();
            let extend = source
                .ext()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string())
                })
                .unwrap_or_default();
            let mut dependencies = Vec::new();
            if let Some(values) = source
                .fields()
                .get("dependencies")
                .and_then(Value::as_object)
            {
                for (name, value) in values {
                    let code = value.as_str().ok_or("Python 依赖必须声明源码字符串")?;
                    dependencies.push(tvbox_compat::PythonModule {
                        name: name.clone(),
                        code: code.to_string(),
                        extend: String::new(),
                    });
                }
            }
            self.python
                .as_ref()
                .unwrap()
                .register_source(tvbox_compat::PythonSource {
                    source_id: id.into(),
                    module: tvbox_compat::PythonModule {
                        name: "spider".into(),
                        code,
                        extend,
                    },
                    dependencies,
                })
                .map_err(|error| error.to_string())?;
            self.python_sources.insert(id.into());
        }
        use tvbox_compat::{PythonCall, PythonMethod};
        let call = match operation {
            ApiOperation::Home => PythonCall::new(PythonMethod::Home, vec![Value::Bool(true)]),
            ApiOperation::HomeVideos => PythonCall::new(PythonMethod::HomeVideo, vec![]),
            ApiOperation::Category { id, page, filters } => PythonCall::new(
                PythonMethod::Category,
                vec![
                    Value::String(id),
                    Value::String(page.to_string()),
                    Value::Bool(true),
                    filters,
                ],
            ),
            ApiOperation::Detail { ids } => PythonCall::new(
                PythonMethod::Detail,
                vec![Value::Array(ids.into_iter().map(Value::String).collect())],
            ),
            ApiOperation::Search { keyword, quick } => PythonCall::new(
                PythonMethod::Search,
                vec![Value::String(keyword), Value::Bool(quick)],
            ),
            ApiOperation::Play { flag, id } => PythonCall::new(
                PythonMethod::Player,
                vec![
                    Value::String(flag),
                    Value::String(id),
                    subscription
                        .document()
                        .get("flags")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                ],
            ),
        };
        let pool = self.python.as_ref().unwrap();
        // Runtime/protocol failures reset the child slot: re-init before a new
        // operation so persistent crawler fields are never assumed still valid.
        if !self.loaded.contains(id) {
            pool.execute(id, PythonCall::new(PythonMethod::Init, vec![]), token)
                .map_err(|error| error.to_string())?;
            self.loaded.insert(id.into());
        }
        let result = pool.execute(id, call, token);
        if result.is_err() {
            self.loaded
                .retain(|source| !self.python_sources.contains(source));
        }
        match result.map_err(|error| error.to_string())? {
            Value::String(text) => serde_json::from_str(&text).map_err(|error| error.to_string()),
            value => Ok(value),
        }
    }

    fn fetch_jar(
        &mut self,
        id: &str,
        subscription: &Subscription,
        operation: ApiOperation,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        if self.jars.is_none() {
            let platform = self
                .jar_platform
                .clone()
                .ok_or("Android JAR 平台上下文未初始化")?;
            let workers = thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1)
                .saturating_sub(1)
                .clamp(1, 3);
            self.jars = Some(Arc::new(
                JarPool::new(platform, workers).map_err(|error| error.to_string())?,
            ));
        }
        if !self.jar_sources.contains_key(id) {
            let source = subscription.source(id).ok_or("JAR 来源不存在")?;
            let reference = source
                .jar()
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    subscription
                        .document()
                        .get("spider")
                        .and_then(Value::as_str)
                })
                .ok_or("JAR 来源未声明模块")?;
            let reference = JarReference::parse(reference).map_err(|error| error.to_string())?;
            if !self.jar_artifacts.contains_key(&reference.location) {
                let artifact = if let Some(digest) = &reference.expected_md5 {
                    self.jar_cache
                        .lookup(&format!("{};md5;{digest}", reference.location), digest)
                        .ok()
                } else {
                    None
                };
                let artifact = if let Some(artifact) = artifact {
                    artifact
                } else {
                    let request = Request::builder(&reference.location)
                        .map_err(|error| error.to_string())?
                        .cancellation_token(network_token(token))
                        .build()
                        .map_err(|error| error.to_string())?;
                    let mut transport = self.http.clone();
                    let response = transport
                        .send(&request)
                        .map_err(|error| error.to_string())?;
                    if !(200..=299).contains(&response.status()) {
                        return Err(format!("JAR 返回 HTTP {}", response.status()));
                    }
                    let original = reference
                        .expected_md5
                        .as_ref()
                        .map(|digest| format!("{};md5;{digest}", reference.location))
                        .unwrap_or_else(|| reference.location.clone());
                    self.jar_cache
                        .publish(&original, response.into_reader())
                        .map_err(|error| error.to_string())?
                };
                if self.jar_artifacts.len() >= 64 {
                    self.jar_artifacts.clear();
                } // Owner refs keep active artifacts alive.
                self.jar_artifacts
                    .insert(reference.location.clone(), artifact);
            }
            let binding = JarSource::new(
                subscription.base().as_str(),
                source.key(),
                source.api(),
                source.ext().cloned(),
                source.jar().unwrap_or(""),
                self.jar_artifacts[&reference.location].clone(),
            )
            .map_err(|error| error.to_string())?;
            if self.jar_sources.len() >= tvbox_compat::MAX_JAR_SOURCES {
                return Err("JAR 来源实例达到上限".into());
            }
            self.jar_sources.insert(id.to_string(), binding);
        }
        let pool = self.jars.as_ref().unwrap();
        let binding = self.jar_sources[id].clone();
        let wait = |call: JarCall| -> Result<JarOutput, String> {
            let ticket = pool
                .submit(binding.clone(), pool.generation(), call)
                .map_err(|error| error.to_string())?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if token.is_cancelled() {
                    ticket.cancel();
                    let _ = pool.cancel_source(binding.clone());
                    return Err("JAR 调用已取消".into());
                }
                match ticket.try_recv() {
                    Ok(Some(result)) => return Ok(result),
                    Err(error) => return Err(error.to_string()),
                    Ok(None) => {}
                }
                if std::time::Instant::now() >= deadline {
                    ticket.cancel();
                    let _ = pool.cancel_source(binding.clone());
                    return Err("JAR 调用超时；底层 Java 调用无法强制终止".into());
                }
                token.wait_cancelled_timeout(std::time::Duration::from_millis(5));
            }
        };
        if !self.loaded.contains(id) {
            wait(JarCall::Init)?;
            self.loaded.insert(id.to_string());
        }
        let call = match operation {
            ApiOperation::Home => JarCall::Home { filter: true },
            ApiOperation::HomeVideos => JarCall::HomeVideo,
            ApiOperation::Category { id, page, filters } => JarCall::Category {
                tid: id,
                page: page.to_string(),
                filter: true,
                ext: filters
                    .as_object()
                    .map(|fields| {
                        fields
                            .iter()
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            ApiOperation::Detail { ids } => JarCall::Detail { ids },
            ApiOperation::Search { keyword, quick } => JarCall::Search {
                keyword,
                quick,
                page: None,
            },
            ApiOperation::Play { flag, id } => JarCall::Player {
                flag,
                id,
                vip_flags: subscription
                    .document()
                    .get("flags")
                    .and_then(Value::as_array)
                    .map(|flags| {
                        flags
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        };
        match wait(call)? {
            JarOutput::Json(value) => Ok(value),
            _ => Err("JAR 返回了不匹配的结果类型".into()),
        }
    }

    fn initialize_script(
        &mut self,
        id: &str,
        subscription: &Subscription,
        token: &CancellationToken,
    ) -> Result<(), String> {
        let source = subscription.source(id).ok_or("来源不存在")?;
        if !self.modules.contains_key(id) {
            if self.modules.len() >= self.scripts.as_ref().unwrap().capacity() {
                let evict = self
                    .modules
                    .keys()
                    .next()
                    .cloned()
                    .ok_or("JS 模块缓存状态无效")?;
                self.scripts
                    .as_mut()
                    .unwrap()
                    .unload(&evict, token.clone())?;
                self.modules.remove(&evict);
                self.loaded.remove(&evict);
            }
            let request = Request::builder(source.api())
                .map_err(|error| error.to_string())?
                .max_response_body_bytes(tvbox_compat::MAX_QUICKJS_MODULE_BYTES)
                .cancellation_token(network_token(token))
                .build()
                .map_err(|error| error.to_string())?;
            let response = NetworkClient::new(self.http.clone())
                .execute(request)
                .map_err(|error| error.to_string())?;
            if !(200..=299).contains(&response.status()) {
                return Err(format!("JS 源返回 HTTP {}", response.status()));
            }
            let code = std::str::from_utf8(response.body())
                .map_err(|_| "JS 源不是 UTF-8")?
                .to_string();
            if code.starts_with("//bb") || code.starts_with("//DRPY") {
                return Err("旧 QuickJS 字节码仍需版本隔离兼容，不能当作源码执行".into());
            }
            let entry = if code.contains("__jsEvalReturn") && !code.contains("export default") {
                QuickJsEntry::CatVodFactory
            } else if code.contains("__JS_SPIDER__") && !code.contains("export default") {
                QuickJsEntry::GlobalSpider
            } else {
                QuickJsEntry::Default
            };
            let control = tvbox_compat::crypto::CryptoContext::new(token);
            let key = tvbox_compat::crypto::hash_hex(
                tvbox_compat::crypto::Hash::Md5,
                id.as_bytes(),
                &control,
            )
            .map_err(|error| error.to_string())?;
            let mut module = QuickJsSource::es_module(source.api(), code)
                .with_entry(entry)
                .with_spider_key(format!("J{key}"));
            if let Some(dependencies) = source
                .fields()
                .get("dependencies")
                .and_then(Value::as_object)
            {
                for (name, code) in dependencies {
                    let code = code.as_str().ok_or("JS 依赖必须是显式源码字符串")?;
                    module.dependencies.insert(name.clone(), code.to_string());
                }
            }
            self.modules.insert(id.to_string(), module);
        }
        self.scripts
            .as_mut()
            .unwrap()
            .load(id, self.modules[id].clone(), token.clone())?;
        self.scripts
            .as_mut()
            .unwrap()
            .call(
                id,
                QuickJsMethod::Init {
                    ext: source
                        .ext()
                        .cloned()
                        .unwrap_or_else(|| Value::String(String::new())),
                },
                token.clone(),
            )
            .map_err(|error| error.to_string())?;
        self.loaded.insert(id.to_string());
        Ok(())
    }
    fn search_all(
        &mut self,
        generation: u64,
        keyword: String,
        token: &CancellationToken,
    ) -> Result<Event, String> {
        if keyword.is_empty() || keyword.len() > 512 {
            return Err("搜索关键词无效".into());
        }
        let subscription = Arc::clone(self.subscription.as_ref().ok_or("请先设置订阅")?);
        let ids = subscription
            .sources()
            .filter(|source| source.searchable())
            .map(|source| source.key().to_string())
            .collect::<Vec<_>>();
        let mut combined = Vec::new();
        let mut retained = 0usize;
        let mut errors = Vec::new();
        let mut append = |id: &str, result: Result<Value, String>| match result {
            Ok(value) => {
                for item in ui::catalog_items(id, &value) {
                    let size = item.retained_bytes();
                    if combined.len() == 4096 || retained.saturating_add(size) > 8 * 1024 * 1024 {
                        break;
                    }
                    retained += size;
                    combined.push(item);
                }
            }
            Err(error) => {
                if errors.len() < 16 {
                    errors.push(format!(
                        "{}: {}",
                        id.chars().take(64).collect::<String>(),
                        error.chars().take(256).collect::<String>()
                    ));
                }
            }
        };
        // HTTP sources run in a bounded native I/O fanout. All clients share one
        // Rustls pool/runtime, not an OS/Tokio thread per source.
        let api_ids = ids
            .iter()
            .filter(|id| {
                subscription
                    .source(id)
                    .is_some_and(|source| matches!(source.kind(), 0 | 1 | 4))
            })
            .cloned()
            .collect::<Vec<_>>();
        for id in &api_ids {
            if !self.apis.contains_key(id) {
                let source = subscription.source(id).unwrap();
                self.apis.insert(
                    id.clone(),
                    ApiSource::with_transport(source, self.http.clone())
                        .map_err(|error| error.to_string())?,
                );
            }
        }
        let topology = tvbox_compat::DeviceTopology::detect();
        let workers = topology.network_workers.min(api_ids.len()).max(1);
        if workers == 1 {
            for id in &api_ids {
                if token.is_cancelled() {
                    return Err("搜索已取消".into());
                }
                let result = self.apis[id]
                    .fetch(
                        ApiOperation::Search {
                            keyword: keyword.clone(),
                            quick: false,
                        },
                        network_token(token),
                    )
                    .map_err(|error| error.to_string());
                append(id, result);
            }
        } else {
            let next_index = std::sync::atomic::AtomicUsize::new(0);
            let slots: Vec<Mutex<Option<Result<Value, String>>>> =
                (0..api_ids.len()).map(|_| Mutex::new(None)).collect();
            let apis_ref = &self.apis;
            let ids_ref = &api_ids;
            let keyword_ref = &keyword;
            let slots_ref = &slots;
            let next_ref = &next_index;
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for worker_idx in 0..workers {
                    let builder = topology.thread_builder(format!("tvbox-search-{worker_idx}"));
                    let handle = builder.spawn_scoped(scope, move || {
                        while !token.is_cancelled() {
                            let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                            if idx >= ids_ref.len() {
                                break;
                            }
                            let id = &ids_ref[idx];
                            let api = apis_ref[id].clone();
                            let result = api
                                .fetch(
                                    ApiOperation::Search {
                                        keyword: keyword_ref.clone(),
                                        quick: false,
                                    },
                                    network_token(token),
                                )
                                .map_err(|error| error.to_string());
                            if let Ok(mut guard) = slots_ref[idx].lock() {
                                *guard = Some(result);
                            }
                        }
                    });
                    if let Ok(handle) = handle {
                        handles.push(handle);
                    }
                }
                // Drain remaining work inline if thread creation was restricted.
                while !token.is_cancelled() {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= ids_ref.len() {
                        break;
                    }
                    let id = &ids_ref[idx];
                    let api = apis_ref[id].clone();
                    let result = api
                        .fetch(
                            ApiOperation::Search {
                                keyword: keyword_ref.clone(),
                                quick: false,
                            },
                            network_token(token),
                        )
                        .map_err(|error| error.to_string());
                    if let Ok(mut guard) = slots_ref[idx].lock() {
                        *guard = Some(result);
                    }
                }
                for handle in handles {
                    let _ = handle.join();
                }
            });
            if token.is_cancelled() {
                return Err("搜索已取消".into());
            }
            for (id, slot) in api_ids.iter().zip(slots) {
                let result = slot
                    .into_inner()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| Err("来源解析异常".into()));
                append(id, result);
            }
        }
        let script_ids = ids
            .iter()
            .filter(|id| {
                subscription
                    .source(id)
                    .is_some_and(|source| source.kind() == 3)
            })
            .cloned()
            .collect::<Vec<_>>();
        // Initialize each source once on its real owner. Calls then queue across
        // fixed QuickJS/JAR owners in batches, preserving same-source ordering.
        if script_ids.iter().any(|id| {
            subscription
                .source(id)
                .is_some_and(|source| tvbox_compat::engine(source.api()) == Some(Engine::QuickJs))
        }) {
            self.ensure_scripts()?;
        }
        for chunk in script_ids.chunks(10) {
            if token.is_cancelled() {
                return Err("搜索已取消".into());
            }
            let mut js_tasks = Vec::new();
            let mut jar_tasks = Vec::new();
            for id in chunk {
                let source = subscription.source(id).unwrap();
                match tvbox_compat::engine(source.api()) {
                    Some(Engine::QuickJs) => {
                        if !self.loaded.contains(id) {
                            if let Err(error) = self.initialize_script(id, &subscription, token) {
                                append(id, Err(error));
                                continue;
                            }
                        }
                        let method = QuickJsMethod::Search {
                            key: keyword.clone(),
                            quick: false,
                        };
                        match self.scripts.as_mut().unwrap() {
                            Scripts::Pool(pool) => match pool.call(id, method, token.clone()) {
                                Ok(task) => js_tasks.push((id, task)),
                                Err(error) => append(id, Err(error.to_string())),
                            },
                            Scripts::Foreground(owner) => append(
                                id,
                                owner
                                    .call(id, method, token.clone())
                                    .map_err(|error| error.to_string())
                                    .and_then(js_json),
                            ),
                        }
                    }
                    Some(Engine::Jar) => {
                        if !self.jar_sources.contains_key(id) || !self.loaded.contains(id) {
                            // fetch_jar binds/initializes once; the first search is
                            // real work, so its result is retained rather than repeated.
                            append(
                                id,
                                self.fetch_jar(
                                    id,
                                    &subscription,
                                    ApiOperation::Search {
                                        keyword: keyword.clone(),
                                        quick: false,
                                    },
                                    token,
                                ),
                            );
                            continue;
                        }
                        let pool = self.jars.as_ref().unwrap();
                        match pool.submit(
                            self.jar_sources[id].clone(),
                            pool.generation(),
                            JarCall::Search {
                                keyword: keyword.clone(),
                                quick: false,
                                page: None,
                            },
                        ) {
                            Ok(ticket) => jar_tasks.push((id, ticket)),
                            Err(error) => append(id, Err(error.to_string())),
                        }
                    }
                    Some(Engine::Python) => append(
                        id,
                        self.fetch_python(
                            id,
                            &subscription,
                            ApiOperation::Search {
                                keyword: keyword.clone(),
                                quick: false,
                            },
                            token,
                        ),
                    ),
                    _ => append(id, Err("未知爬虫引擎".into())),
                }
            }
            for (id, task) in js_tasks {
                append(
                    id,
                    task.wait()
                        .map_err(|error| error.to_string())
                        .and_then(js_json),
                );
            }
            for (id, ticket) in jar_tasks {
                if token.is_cancelled() {
                    ticket.cancel();
                    return Err("搜索已取消".into());
                }
                append(
                    id,
                    ticket
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .map_err(|error| error.to_string())
                        .and_then(|output| match output {
                            JarOutput::Json(value) => Ok(value),
                            _ => Err("JAR 搜索结果类型无效".into()),
                        }),
                );
            }
        }
        if token.is_cancelled() {
            return Err("搜索已取消".into());
        }
        Ok(Event::Items {
            generation,
            page: Page::Search,
            source: None,
            title: format!("搜索 · {}", keyword.chars().take(128).collect::<String>()),
            items: combined,
            message: if errors.is_empty() {
                String::new()
            } else {
                format!("部分来源不可用: {}", errors.join("; "))
            },
        })
    }

    fn dav(&self) -> Result<(crate::webdav::WebDavClient, Option<String>), String> {
        let settings = self
            .user
            .setting("webdav")
            .map_err(|error| error.to_string())?
            .ok_or("请先配置 WebDAV")?;
        let base = settings
            .get("base")
            .and_then(Value::as_str)
            .ok_or("WebDAV 地址无效")?;
        let authorization =
            if let Some(auth) = settings.get("authorization").and_then(Value::as_str) {
                Some(auth.to_string())
            } else if let Some(user) = settings
                .get("username")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                if user.contains(':') {
                    return Err("WebDAV Basic 用户名不能含冒号".into());
                }
                let password = settings
                    .get("password")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let token = CancellationToken::new();
                let context = tvbox_compat::crypto::CryptoContext::new(&token);
                Some(format!(
                    "Basic {}",
                    tvbox_compat::crypto::encode_base64(
                        format!("{user}:{password}").as_bytes(),
                        &context
                    )
                    .map_err(|error| error.to_string())?
                ))
            } else {
                None
            };
        Ok((
            crate::webdav::WebDavClient::new(base, authorization.clone())
                .map_err(|error| error.to_string())?,
            authorization,
        ))
    }

    fn run(
        &mut self,
        generation: u64,
        command: Command,
        token: &CancellationToken,
    ) -> Result<Event, String> {
        if token.is_cancelled() {
            return Err("请求已取消".into());
        }
        let mut source = None;
        let page;
        let title;
        let items;
        let mut message = String::new();
        match command {
            Command::Subtitle { url, headers } => {
                let format = crate::subtitle::Format::infer(&url)
                    .ok_or("字幕扩展名不支持，请选择 SRT/VTT/ASS/SSA/SUP")?;
                let mut request = Request::builder(&url)
                    .map_err(|error| error.to_string())?
                    .max_response_body_bytes(tvbox_subtitle::MAX_INPUT_BYTES)
                    .cancellation_token(network_token(token))
                    .redirect_policy(tvbox_network::RedirectPolicy {
                        max_redirects: 8,
                        allow_cross_origin: true,
                        preserve_method: false,
                    });
                if let Some(headers) = headers.as_object() {
                    for (key, value) in headers {
                        let value = value.as_str().ok_or("字幕请求头必须是字符串")?;
                        request = request
                            .header(key, value)
                            .map_err(|error| error.to_string())?;
                    }
                }
                let response = NetworkClient::new(self.http.clone())
                    .execute(request.build().map_err(|error| error.to_string())?)
                    .map_err(|error| error.to_string())?;
                if !(200..=299).contains(&response.status()) {
                    return Err(format!("字幕返回 HTTP {}", response.status()));
                }
                let _permit = tvbox_compat::resources::CpuGovernor::global()
                    .acquire(
                        token,
                        std::time::Instant::now() + std::time::Duration::from_secs(5),
                    )
                    .map_err(|_| "字幕解析任务取消或过期")?;
                let track = crate::subtitle::SubtitleHandle::new(crate::subtitle::Track::load(
                    response.body(),
                    format,
                )?);
                return Ok(Event::Subtitle { generation, track });
            }
            Command::LiveUrl(url) => {
                self.user
                    .set_setting("live_url", Value::String(url))
                    .map_err(|error| error.to_string())?;
                return self.run(generation, Command::Live, token);
            }
            Command::Live => {
                let subscription = self.subscription.as_ref().cloned();
                let override_url = self
                    .user
                    .setting("live_url")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_str().map(str::to_string));
                let external =
                    override_url.map(|url| serde_json::json!([{"name":"自定义直播","url":url}]));
                let lives = external
                    .as_ref()
                    .or_else(|| {
                        subscription
                            .as_ref()
                            .and_then(|subscription| subscription.live_config())
                    })
                    .ok_or("没有直播配置")?;
                let base = subscription
                    .as_ref()
                    .map(|subscription| subscription.base());
                let mut channels =
                    crate::live::inline_json(lives, base).map_err(|error| error.to_string())?;
                for group in lives.as_array().ok_or("直播配置不是数组")? {
                    let Some(mut url) =
                        group.get("url").and_then(Value::as_str).map(str::to_string)
                    else {
                        continue;
                    };
                    if let Some(query) = url.strip_prefix("proxy://") {
                        url = url::form_urlencoded::parse(query.as_bytes())
                            .find(|(key, _)| key == "ext" || key == "url")
                            .map(|(_, value)| value.into_owned())
                            .ok_or("直播代理 URL 缺少地址")?;
                    }
                    let base = url::Url::parse(&url).map_err(|_| "直播 URL 无效")?;
                    let request = Request::builder(&url)
                        .map_err(|error| error.to_string())?
                        .max_response_body_bytes(crate::live::MAX_LIVE_BYTES)
                        .cancellation_token(network_token(token))
                        .build()
                        .map_err(|error| error.to_string())?;
                    let response = NetworkClient::new(self.http.clone())
                        .execute(request)
                        .map_err(|error| error.to_string())?;
                    if !(200..=299).contains(&response.status()) {
                        return Err(format!("直播配置返回 HTTP {}", response.status()));
                    }
                    match crate::live::parse(response.body(), Some(&base)) {
                        Ok(mut loaded) => channels.append(&mut loaded),
                        Err(crate::live::LiveError::HlsPlaylist) => {
                            channels.push(crate::live::Channel {
                                name: group
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("直播")
                                    .into(),
                                group: String::new(),
                                urls: vec![url],
                                logo: None,
                                epg_id: None,
                            })
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                    if channels.len() > crate::live::MAX_CHANNELS {
                        return Err("直播频道数量超过上限".into());
                    }
                }
                items = channels
                    .into_iter()
                    .map(|channel| {
                        item(
                            channel.name.clone(),
                            channel.group,
                            ui::Action::Play {
                                source: "__live".into(),
                                flag: "live".into(),
                                id: channel.urls[0].clone(),
                                video_id: channel.name.clone(),
                                title: Arc::from("直播"),
                            },
                        )
                    })
                    .collect();
                page = Page::Live;
                title = "直播频道".into();
            }
            Command::Subscription { url } => {
                let request = Request::builder(&url)
                    .map_err(|error| error.to_string())?
                    .max_response_body_bytes(tvbox_config::MAX_DOCUMENT)
                    .cancellation_token(network_token(token))
                    .build()
                    .map_err(|error| error.to_string())?;
                let response = NetworkClient::new(self.http.clone())
                    .execute(request)
                    .map_err(|error| error.to_string())?;
                if !(200..=299).contains(&response.status()) {
                    return Err(format!("订阅返回 HTTP {}", response.status()));
                }
                let subscription = Subscription::parse(&url, response.body())
                    .map_err(|error| format!("订阅无效: {error:?}"))?;
                if token.is_cancelled() {
                    return Err("请求已取消".into());
                }
                self.configuration
                    .write(&serde_json::json!({"url":url,"subscription":subscription.document()}))
                    .map_err(|error| error.to_string())?;
                if let Some(pool) = &self.jars {
                    for binding in self.jar_sources.values() {
                        let _ = pool.submit(binding.clone(), pool.generation(), JarCall::Destroy);
                    }
                }
                self.jar_sources.clear();
                self.jar_artifacts.clear();
                if let Some(scripts) = &mut self.scripts {
                    for id in self
                        .loaded
                        .iter()
                        .filter(|id| self.modules.contains_key(*id))
                    {
                        scripts.unload(id, token.clone())?;
                    }
                }
                if let Some(pool) = self.python.take() {
                    pool.shutdown();
                }
                self.python_sources.clear();
                self.proxy.clear();
                self.subscription = Some(Arc::new(subscription));
                self.apis.clear();
                self.loaded.clear();
                self.modules.clear();
                page = Page::Sources;
                title = "订阅与来源".into();
                items = self.sources()?;
            }
            Command::Sources => {
                page = Page::Sources;
                title = "订阅与来源".into();
                items = self.sources()?;
                if items.is_empty() {
                    message = "未设置订阅。可通过原生输入或本地管理设置 URL。".into();
                }
            }
            Command::Home { source: id } => {
                self.user
                    .activate_source(&id)
                    .map_err(|error| error.to_string())?;
                let result = self.fetch(&id, ApiOperation::Home, token)?;
                page = Page::Catalog;
                title = "分类与推荐".into();
                items = ui::category_items(&id, &result);
                source = Some(id);
            }
            Command::Catalog {
                source: id,
                id: category,
                page: position,
            } => {
                let result = self.fetch(
                    &id,
                    ApiOperation::Category {
                        id: category,
                        page: position,
                        filters: serde_json::json!({}),
                    },
                    token,
                )?;
                page = Page::Catalog;
                title = format!("影视目录 · 第 {position} 页");
                items = ui::catalog_items(&id, &result);
                source = Some(id);
            }
            Command::Detail {
                source: id,
                id: video,
            } => {
                let result = self.fetch(&id, ApiOperation::Detail { ids: vec![video] }, token)?;
                page = Page::Detail;
                title = "播放列表".into();
                items = ui::episode_items(&id, &result);
                source = Some(id);
            }
            Command::SearchAll { keyword } => return self.search_all(generation, keyword, token),
            Command::Search {
                source: id,
                keyword,
            } => {
                let result = self.fetch(
                    &id,
                    ApiOperation::Search {
                        keyword: keyword.clone(),
                        quick: false,
                    },
                    token,
                )?;
                page = Page::Search;
                title = format!("搜索 · {keyword}");
                items = ui::catalog_items(&id, &result);
                source = Some(id);
            }
            Command::Play {
                source: id,
                flag,
                id: episode,
                video_id,
                title,
            } => {
                if id == "__live" {
                    return Ok(Event::Player {
                        generation,
                        source: id,
                        result: serde_json::json!({"url":episode,"parse":0,"flag":flag}),
                    });
                }
                let result = self.fetch(&id, ApiOperation::Play { flag, id: episode }, token)?;
                let parsers = self
                    .subscription
                    .as_ref()
                    .and_then(|subscription| subscription.parser_config());
                let mut result = crate::play_resolver::resolve(
                    result,
                    parsers,
                    &self.http,
                    network_token(token),
                )?;
                let resume = self
                    .user
                    .history(&id, &video_id)
                    .map_err(|error| error.to_string())?
                    .map(|record| record.position_ms)
                    .unwrap_or(0);
                let fields = result.as_object_mut().ok_or("播放信息无效")?;
                fields.insert("video_id".into(), Value::String(video_id));
                fields.insert("title".into(), Value::String(title));
                fields.insert("resume_ms".into(), Value::from(resume));
                return Ok(Event::Player {
                    generation,
                    source: id,
                    result,
                });
            }
            Command::History(record) => {
                self.user
                    .record_history(record)
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Notice {
                    generation,
                    message: String::new(),
                });
            }
            Command::Library { favorites } => {
                let records = if favorites {
                    self.user.favorites_page(0, 100)
                } else {
                    self.user.history_page(0, 100)
                }
                .map_err(|error| error.to_string())?;
                items = records
                    .into_iter()
                    .map(|record| {
                        item(
                            record.title,
                            format!("{} ms", record.position_ms),
                            ui::Action::Detail {
                                source: record.source,
                                id: record.id,
                            },
                        )
                    })
                    .collect();
                page = if favorites {
                    Page::Favorites
                } else {
                    Page::History
                };
                title = if favorites { "收藏" } else { "观看历史" }.into();
            }
            Command::Setting { key, value } => {
                self.user
                    .set_setting(&key, value)
                    .map_err(|error| error.to_string())?;
                return self.run(generation, Command::Settings, token);
            }
            Command::Settings => {
                page = Page::Settings;
                title = "设置".into();
                let enabled = self
                    .user
                    .setting("downmix")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                items = vec![
                    item(
                        "立体声下混",
                        if enabled { "开启" } else { "关闭" },
                        ui::Action::Setting {
                            key: "downmix".into(),
                            value: Value::Bool(!enabled),
                        },
                    ),
                    item("来源列表", "更换订阅来源", ui::Action::Open(Page::Sources)),
                    item(
                        "订阅 URL",
                        "添加或切换订阅",
                        ui::Action::Edit(ui::InputKind::Subscription),
                    ),
                    item(
                        "WebDAV 地址",
                        "设置挂载地址",
                        ui::Action::Edit(ui::InputKind::WebDavBase),
                    ),
                    item(
                        "WebDAV 用户名",
                        "设置用户名",
                        ui::Action::Edit(ui::InputKind::WebDavUser),
                    ),
                    item(
                        "WebDAV 密码",
                        "设置密码",
                        ui::Action::Edit(ui::InputKind::WebDavPassword),
                    ),
                ];
            }
            Command::WebDavSetting { field, value } => {
                if !matches!(field.as_str(), "base" | "username" | "password") || value.len() > 8192
                {
                    return Err("WebDAV 设置无效".into());
                }
                let mut settings = self
                    .user
                    .setting("webdav")
                    .map_err(|error| error.to_string())?
                    .unwrap_or_else(|| serde_json::json!({}));
                settings
                    .as_object_mut()
                    .ok_or("WebDAV 设置无效")?
                    .insert(field, Value::String(value));
                self.user
                    .set_setting("webdav", settings)
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Notice {
                    generation,
                    message: "WebDAV 设置已保存".into(),
                });
            }
            Command::Favorite { source, id, title } => {
                let updated_at_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
                    .unwrap_or(0);
                self.user
                    .add_favorite(tvbox_config::user_state::LibraryRecord {
                        source,
                        id,
                        title,
                        poster: String::new(),
                        position_ms: 0,
                        duration_ms: 0,
                        updated_at_ms,
                    })
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Notice {
                    generation,
                    message: "已加入收藏".into(),
                });
            }
            Command::DavMedia { url, title } => {
                let (client, authorization) = self.dav()?;
                let target = client.resolve(&url).map_err(|error| error.to_string())?;
                let mut headers = serde_json::Map::new();
                if let Some(authorization) = authorization {
                    headers.insert("Authorization".into(), Value::String(authorization));
                }
                return Ok(Event::Player {
                    generation,
                    source: "__webdav".into(),
                    result: serde_json::json!({"url":target.as_str(),"title":title,"headers":headers,"parse":0}),
                });
            }
            Command::WebDav { directory } => {
                let settings = self
                    .user
                    .setting("webdav")
                    .map_err(|error| error.to_string())?
                    .ok_or("请先配置 WebDAV 地址及授权")?;
                let base = settings
                    .get("base")
                    .and_then(Value::as_str)
                    .ok_or("WebDAV 地址无效")?;
                let authorization =
                    if let Some(auth) = settings.get("authorization").and_then(Value::as_str) {
                        Some(auth.to_string())
                    } else if let Some(user) = settings
                        .get("username")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                    {
                        let password = settings
                            .get("password")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let control = tvbox_compat::crypto::CryptoContext::new(token);
                        Some(format!(
                            "Basic {}",
                            tvbox_compat::crypto::encode_base64(
                                format!("{user}:{password}").as_bytes(),
                                &control
                            )
                            .map_err(|error| error.to_string())?
                        ))
                    } else {
                        None
                    };
                let client = crate::webdav::WebDavClient::new(base, authorization)
                    .map_err(|error| error.to_string())?;
                let entries = client
                    .list(
                        if directory.is_empty() {
                            base
                        } else {
                            &directory
                        },
                        network_token(token),
                    )
                    .map_err(|error| error.to_string())?;
                items = entries
                    .into_iter()
                    .map(|entry| {
                        item(
                            entry.name.clone(),
                            if entry.directory {
                                "目录".into()
                            } else {
                                entry
                                    .size
                                    .map(|size| format!("{size} bytes"))
                                    .unwrap_or_default()
                            },
                            if entry.directory {
                                ui::Action::BrowseDav(entry.url.to_string())
                            } else {
                                ui::Action::DavMedia {
                                    url: entry.url.to_string(),
                                    title: entry.name.clone(),
                                }
                            },
                        )
                    })
                    .collect();
                page = Page::WebDav;
                title = "WebDAV".into();
            }
        }
        Ok(Event::Items {
            generation,
            page,
            source,
            title,
            items,
            message,
        })
    }
}
