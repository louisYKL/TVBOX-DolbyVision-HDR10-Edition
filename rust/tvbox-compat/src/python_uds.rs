//! Python/Pyramid execution owned by Rust, never by an embedded interpreter.
//!
//! A caller supplies an executable CPython (3.8+) and a private app-owned directory.
//! Children are launched with `-I -S -B`, no inherited environment or pipes, and a
//! fresh process group. The bundled worker connects only to a 0600 Unix socket.
//! Two fixed slots retain up to 16 source instances each; registration is immutable
//! until explicitly removed. Calls accepted on a slot execute in FIFO order.
//!
//! `PythonHost` is the only supported networking/DOM/crypto/cache/proxy bridge.
//! Host implementations MUST obey the supplied deadline/cancellation context. A
//! stuck host callback cannot prevent its child being killed or its caller returning,
//! but reserves its slot until it returns (we never spawn unbounded replacement
//! threads). Isolated mode is NOT an OS security sandbox for hostile source code.

use crate::CancellationToken;
#[cfg(any(unix, test))]
use crate::MAX_IPC_FRAME_BYTES;
#[cfg(unix)]
use crate::MAX_PYTHON_WORKERS;
use serde_json::Value;
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const PYTHON_UDS_WORKER: &str = include_str!("../worker/python_uds_worker.py");
pub const MAX_PYTHON_UDS_SOURCES: usize = 32;
pub const MAX_PYTHON_UDS_MODULES: usize = 16;
pub const MAX_PYTHON_UDS_MODULE_BYTES: usize = 1024 * 1024;
pub const MAX_PYTHON_UDS_SOURCE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PYTHON_UDS_CONFIG_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PYTHON_UDS_PENDING: usize = 64;
pub const PYTHON_UDS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PythonUdsError {
    UnsupportedPlatform,
    InvalidConfig(String),
    Limit(String),
    UnknownSource,
    Busy,
    Shutdown,
    Cancelled,
    Timeout,
    Protocol(String),
    Process(String),
    Crawler(String),
    Unsupported(String),
}
impl fmt::Display for PythonUdsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Python UDS: {self:?}")
    }
}
impl std::error::Error for PythonUdsError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PythonModule {
    pub name: String,
    pub code: String,
    /// Pyramid's setExtendInfo value for a declared dependency.
    pub extend: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PythonSource {
    pub source_id: String,
    pub module: PythonModule,
    /// Only these source modules may be loaded by loadModule/loadSpider/import.
    pub dependencies: Vec<PythonModule>,
}
#[derive(Clone, Debug)]
pub struct PythonUdsConfig {
    /// Absolute executable path, supplied/extracted by the application, never installed here.
    pub interpreter: PathBuf,
    /// Existing, non-symlink directory owned by the app uid, permissions 0700.
    pub app_directory: PathBuf,
    /// Trusted absolute directories containing explicitly provisioned Python dependencies.
    /// Appended AFTER isolated stdlib paths, never PYTHONPATH or current directory.
    pub dependency_paths: Vec<PathBuf>,
    pub workers: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PythonMethod {
    Init,
    Home,
    HomeVideo,
    Category,
    Detail,
    Search,
    Player,
    Live,
    Proxy,
}
impl PythonMethod {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Home => "home",
            Self::HomeVideo => "homeVideo",
            Self::Category => "category",
            Self::Detail => "detail",
            Self::Search => "search",
            Self::Player => "player",
            Self::Live => "live",
            Self::Proxy => "proxy",
        }
    }
}
/// Pyramid signatures: init([extend]), home(filter), homeVideo(),
/// category(tid, page-string, filter, extend-object), detail(ids-array),
/// search(key, quick[, page-string]), player(flag, id, vipFlags-array),
/// live(url), proxy(param-object). Proxy returns status/mime/body_base64/headers.
#[derive(Clone, Debug)]
pub struct PythonCall {
    pub method: PythonMethod,
    pub args: Vec<Value>,
    pub timeout: Duration,
}
impl PythonCall {
    pub fn new(method: PythonMethod, args: Vec<Value>) -> Self {
        Self {
            method,
            args,
            timeout: PYTHON_UDS_TIMEOUT,
        }
    }
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PythonCapability {
    Http,
    DomXpath,
    DomPdfh,
    DomPdfa,
    DomJsonpath,
    Crypto,
    ProxyUrl,
    Cache,
    Log,
}
impl PythonCapability {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::DomXpath => "dom.xpath",
            Self::DomPdfh => "dom.pdfh",
            Self::DomPdfa => "dom.pdfa",
            Self::DomJsonpath => "dom.jsonpath",
            Self::Crypto => "crypto",
            Self::ProxyUrl => "proxy.url",
            Self::Cache => "cache",
            Self::Log => "log",
        }
    }
    #[cfg(unix)]
    fn parse(name: &str) -> Option<Self> {
        [
            Self::Http,
            Self::DomXpath,
            Self::DomPdfh,
            Self::DomPdfa,
            Self::DomJsonpath,
            Self::Crypto,
            Self::ProxyUrl,
            Self::Cache,
            Self::Log,
        ]
        .into_iter()
        .find(|cap| cap.wire_name() == name)
    }
}
#[derive(Clone, Debug)]
pub struct PythonHostRequest {
    pub source_id: String,
    pub capability: PythonCapability,
    pub payload: Value,
}
#[derive(Clone)]
pub struct PythonHostContext {
    pub cancellation: CancellationToken,
    pub deadline: Instant,
    abort: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl PythonHostContext {
    pub fn check(&self) -> Result<(), PythonUdsError> {
        if self.cancellation.is_cancelled() || self.abort.load(std::sync::atomic::Ordering::Acquire)
        {
            Err(PythonUdsError::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(PythonUdsError::Timeout)
        } else {
            Ok(())
        }
    }
}
/// Each advertised capability must implement real work and bounded JSON results.
/// HTTP response DTO: {status, headers, body_base64[, encoding, cookies, url]}.
/// DOM xpath must return JSON scalar values (element-node handles are unsupported).
/// Crypto uses {operation, payload}; the host must reject unknown operations.
/// Never call this pool recursively from a host callback.
pub trait PythonHost: Send + Sync + 'static {
    fn capabilities(&self) -> Vec<PythonCapability>;
    fn request(
        &self,
        request: &PythonHostRequest,
        context: &PythonHostContext,
    ) -> Result<Value, PythonUdsError>;
}
pub struct UnsupportedPythonHost;
impl PythonHost for UnsupportedPythonHost {
    fn capabilities(&self) -> Vec<PythonCapability> {
        Vec::new()
    }
    fn request(
        &self,
        _: &PythonHostRequest,
        _: &PythonHostContext,
    ) -> Result<Value, PythonUdsError> {
        Err(PythonUdsError::Unsupported(
            "no Python SDK host installed".into(),
        ))
    }
}

#[cfg(any(unix, test))]
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
        && ![
            "base",
            "requests",
            "lxml",
            "tvbox_host",
            "Crypto",
            "Cryptodome",
        ]
        .contains(&name)
}
#[cfg(any(unix, test))]
fn validate_source(source: &PythonSource) -> Result<usize, PythonUdsError> {
    if source.source_id.is_empty()
        || source.source_id.len() > 256
        || source.source_id.chars().any(char::is_control)
    {
        return Err(PythonUdsError::InvalidConfig(
            "invalid source identifier".into(),
        ));
    }
    if source.dependencies.len() + 1 > MAX_PYTHON_UDS_MODULES {
        return Err(PythonUdsError::Limit(
            "at most 16 modules per source".into(),
        ));
    }
    let mut names = std::collections::HashSet::new();
    let mut bytes = source.source_id.len();
    for module in std::iter::once(&source.module).chain(&source.dependencies) {
        if !valid_name(&module.name) || !names.insert(&module.name) || module.code.is_empty() {
            return Err(PythonUdsError::InvalidConfig(
                "invalid/duplicate module name or empty code".into(),
            ));
        }
        if module.code.len() > MAX_PYTHON_UDS_MODULE_BYTES || module.extend.len() > 65536 {
            return Err(PythonUdsError::Limit("module/extend byte bound".into()));
        }
        bytes += module.name.len() + module.code.len() + module.extend.len();
    }
    if bytes > MAX_PYTHON_UDS_SOURCE_BYTES {
        return Err(PythonUdsError::Limit("source config exceeds 2 MiB".into()));
    }
    // Escaping can grow JSON well beyond the raw-source bound. Check actual wire bytes too.
    encode(&source_dto(source))?;
    Ok(bytes)
}
#[cfg(any(unix, test))]
fn module_dto(module: &PythonModule) -> Value {
    serde_json::json!({"name":module.name,"code":module.code,"extend":module.extend})
}
#[cfg(any(unix, test))]
fn source_dto(source: &PythonSource) -> Value {
    serde_json::json!({"source_id":source.source_id,"module":module_dto(&source.module),
        "dependencies":source.dependencies.iter().map(module_dto).collect::<Vec<_>>()})
}
#[cfg(any(unix, test))]
fn check_json(value: &Value) -> Result<(), PythonUdsError> {
    fn visit(v: &Value, depth: usize, nodes: &mut usize) -> Result<(), PythonUdsError> {
        *nodes += 1;
        if depth > 32 || *nodes > 65536 {
            return Err(PythonUdsError::Limit("JSON depth/node bound".into()));
        }
        match v {
            Value::Array(a) => {
                for v in a {
                    visit(v, depth + 1, nodes)?;
                }
            }
            Value::Object(o) => {
                for (k, v) in o {
                    if k.len() > 4096 {
                        return Err(PythonUdsError::Limit("JSON key bound".into()));
                    }
                    visit(v, depth + 1, nodes)?;
                }
            }
            Value::String(s) if s.len() > MAX_IPC_FRAME_BYTES => {
                return Err(PythonUdsError::Limit("JSON string bound".into()))
            }
            _ => (),
        }
        Ok(())
    }
    visit(value, 0, &mut 0)
}
#[cfg(any(unix, test))]
fn encode(value: &Value) -> Result<Vec<u8>, PythonUdsError> {
    check_json(value)?;
    let bytes = serde_json::to_vec(value).map_err(|e| PythonUdsError::Protocol(e.to_string()))?;
    if bytes.is_empty() || bytes.len() > MAX_IPC_FRAME_BYTES {
        return Err(PythonUdsError::Limit("JSON frame exceeds 4 MiB".into()));
    }
    Ok(bytes)
}
#[cfg(any(unix, test))]
fn validate_call(call: &PythonCall) -> Result<(), PythonUdsError> {
    let a = &call.args;
    let strings = |v: &Value| {
        v.as_array()
            .map(|a| a.len() <= 1024 && a.iter().all(Value::is_string))
            .unwrap_or(false)
    };
    let good = match call.method {
        PythonMethod::Init => a.is_empty() || (a.len() == 1 && a[0].is_string()),
        PythonMethod::Home => a.len() == 1 && a[0].is_boolean(),
        PythonMethod::HomeVideo => a.is_empty(),
        PythonMethod::Category => {
            a.len() == 4
                && a[0].is_string()
                && a[1].is_string()
                && a[2].is_boolean()
                && a[3].is_object()
        }
        PythonMethod::Detail => a.len() == 1 && strings(&a[0]),
        PythonMethod::Search => {
            (a.len() == 2 || a.len() == 3)
                && a[0].is_string()
                && a[1].is_boolean()
                && (a.len() == 2 || a[2].is_string())
        }
        PythonMethod::Player => {
            a.len() == 3 && a[0].is_string() && a[1].is_string() && strings(&a[2])
        }
        PythonMethod::Live => a.len() == 1 && a[0].is_string(),
        PythonMethod::Proxy => a.len() == 1 && a[0].is_object(),
    };
    if !good {
        return Err(PythonUdsError::InvalidConfig(
            "arguments do not match Pyramid signature".into(),
        ));
    }
    encode(
        &serde_json::json!({"v":1,"kind":"call","id":u64::MAX,"source_id":"x".repeat(256),
        "method":call.method.wire_name(),"args":a}),
    )?;
    Ok(())
}

#[cfg(unix)]
mod platform {
    use super::*;
    use crate::subprocess::GuardedChild;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Condvar, Mutex};
    use std::thread;

    type ChildHandle = Arc<Mutex<Option<GuardedChild>>>;
    fn io_error(e: io::Error) -> PythonUdsError {
        PythonUdsError::Process(e.to_string())
    }
    fn private_dir(path: &std::path::Path) -> Result<(), PythonUdsError> {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        let m = fs::symlink_metadata(path).map_err(io_error)?;
        if !path.is_absolute()
            || !m.is_dir()
            || m.file_type().is_symlink()
            || m.uid() != unsafe { geteuid() }
            || m.permissions().mode() & 0o077 != 0
        {
            return Err(PythonUdsError::InvalidConfig(
                "app directory must be absolute, app-owned and private (0700)".into(),
            ));
        }
        Ok(())
    }
    fn kill(handle: &ChildHandle) {
        if let Some(mut child) = handle.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Worker {
        child: ChildHandle,
        stream: UnixStream,
        _directory: Directory,
        configured: HashSet<String>,
    }
    impl Drop for Worker {
        fn drop(&mut self) {
            kill(&self.child);
        }
    }
    type ActiveControl = (ChildHandle, Arc<AtomicBool>, Arc<Mutex<bool>>);
    struct Slot {
        worker: Option<Worker>,
        active: bool,
        control: Option<ActiveControl>,
    }
    struct Registration {
        source: PythonSource,
        slot: usize,
        bytes: usize,
    }
    struct State {
        slots: Vec<Slot>,
        sources: HashMap<String, Registration>,
        bytes: usize,
        queue: VecDeque<(u64, usize)>,
        shutdown: bool,
    }
    struct Inner {
        config: PythonUdsConfig,
        host: Arc<dyn PythonHost>,
        capabilities: Vec<PythonCapability>,
        state: Mutex<State>,
        changed: Condvar,
        sequence: AtomicU64,
    }
    impl Drop for Inner {
        fn drop(&mut self) {
            for slot in &mut self
                .state
                .get_mut()
                .unwrap_or_else(|p| p.into_inner())
                .slots
            {
                slot.worker.take();
            }
        }
    }
    fn abort_call(child: &ChildHandle, abort: &Arc<AtomicBool>, running: &Arc<Mutex<bool>>) {
        let active = running.lock().unwrap_or_else(|p| p.into_inner());
        if *active {
            abort.store(true, Ordering::Release);
            kill(child);
        }
    }
    fn shutdown(inner: &Inner) {
        let (workers, controls) = {
            let mut s = inner.state.lock().unwrap_or_else(|p| p.into_inner());
            s.shutdown = true;
            let workers = s
                .slots
                .iter_mut()
                .filter_map(|s| s.worker.take())
                .collect::<Vec<_>>();
            let controls = s
                .slots
                .iter()
                .filter_map(|s| s.control.clone())
                .collect::<Vec<_>>();
            (workers, controls)
        };
        inner.changed.notify_all();
        for (child, abort, running) in controls {
            abort_call(&child, &abort, &running);
        }
        drop(workers);
    }
    struct PoolOwner(Arc<Inner>);
    impl Drop for PoolOwner {
        fn drop(&mut self) {
            shutdown(&self.0);
        }
    }
    /// Cloneable application-owned pool. Last owner drop kills children even if a host is stuck.
    #[derive(Clone)]
    pub struct PythonUdsPool {
        inner: Arc<Inner>,
        _owner: Arc<PoolOwner>,
    }
    impl PythonUdsPool {
        pub fn new(
            config: PythonUdsConfig,
            host: Arc<dyn PythonHost>,
        ) -> Result<Self, PythonUdsError> {
            if config.workers == 0 || config.workers > MAX_PYTHON_WORKERS {
                return Err(PythonUdsError::InvalidConfig(
                    "worker count must be 1..=2".into(),
                ));
            }
            private_dir(&config.app_directory)?;
            let interpreter = fs::metadata(&config.interpreter).map_err(io_error)?;
            if !config.interpreter.is_absolute()
                || !interpreter.is_file()
                || interpreter.permissions().mode() & 0o111 == 0
            {
                return Err(PythonUdsError::InvalidConfig(
                    "absolute executable interpreter required".into(),
                ));
            }
            if config.dependency_paths.len() > 16 {
                return Err(PythonUdsError::Limit(
                    "dependency paths capped at 16".into(),
                ));
            }
            for path in &config.dependency_paths {
                if !path.is_absolute()
                    || path
                        .to_str()
                        .map(|s| s.len() > 4096 || s.chars().any(char::is_control))
                        .unwrap_or(true)
                    || !fs::metadata(path).map_err(io_error)?.is_dir()
                {
                    return Err(PythonUdsError::InvalidConfig(
                        "invalid dependency path".into(),
                    ));
                }
            }
            let capabilities = host.capabilities();
            if capabilities.len() > 9
                || capabilities
                    .iter()
                    .enumerate()
                    .any(|(i, c)| capabilities[..i].contains(c))
            {
                return Err(PythonUdsError::InvalidConfig(
                    "invalid duplicate host capability".into(),
                ));
            }
            let slots = (0..config.workers)
                .map(|_| Slot {
                    worker: None,
                    active: false,
                    control: None,
                })
                .collect();
            let inner = Arc::new(Inner {
                config,
                host,
                capabilities,
                state: Mutex::new(State {
                    slots,
                    sources: HashMap::new(),
                    bytes: 0,
                    queue: VecDeque::new(),
                    shutdown: false,
                }),
                changed: Condvar::new(),
                sequence: AtomicU64::new(1),
            });
            Ok(Self {
                _owner: Arc::new(PoolOwner(Arc::clone(&inner))),
                inner,
            })
        }
        pub fn shutdown(&self) {
            shutdown(&self.inner);
        }
        pub fn register_source(&self, source: PythonSource) -> Result<(), PythonUdsError> {
            let bytes = validate_source(&source)?;
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.shutdown {
                return Err(PythonUdsError::Shutdown);
            }
            if let Some(old) = state.sources.get(&source.source_id) {
                return if old.source == source {
                    Ok(())
                } else {
                    Err(PythonUdsError::InvalidConfig(
                        "source identity is immutable; remove before replacing".into(),
                    ))
                };
            }
            if state.sources.len() >= MAX_PYTHON_UDS_SOURCES
                || state.bytes + bytes > MAX_PYTHON_UDS_CONFIG_BYTES
            {
                return Err(PythonUdsError::Limit("source registry bound".into()));
            }
            let Some(slot) = (0..state.slots.len())
                .min_by_key(|slot| state.sources.values().filter(|s| s.slot == *slot).count())
            else {
                return Err(PythonUdsError::InvalidConfig(
                    "at least one Python worker is required".into(),
                ));
            };
            if state.sources.values().filter(|s| s.slot == slot).count() >= 16 {
                return Err(PythonUdsError::Limit("16 sources per child".into()));
            }
            state.bytes += bytes;
            state.sources.insert(
                source.source_id.clone(),
                Registration {
                    source,
                    slot,
                    bytes,
                },
            );
            Ok(())
        }
        /// Removal resets ALL idle source state on the same slot. Never evicts live state silently.
        pub fn remove_source(&self, source_id: &str) -> Result<(), PythonUdsError> {
            let (slot, worker) = {
                let mut s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
                if s.shutdown {
                    return Err(PythonUdsError::Shutdown);
                }
                let slot = s
                    .sources
                    .get(source_id)
                    .ok_or(PythonUdsError::UnknownSource)?
                    .slot;
                if s.slots[slot].active || s.queue.iter().any(|(_, n)| *n == slot) {
                    return Err(PythonUdsError::Busy);
                }
                let Some(old) = s.sources.remove(source_id) else {
                    return Err(PythonUdsError::UnknownSource);
                };
                s.bytes -= old.bytes;
                s.slots[slot].active = true; // Keep the slot reserved until its old process has been reaped.
                (slot, s.slots[slot].worker.take())
            };
            drop(worker);
            self.inner
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .slots[slot]
                .active = false;
            self.inner.changed.notify_all();
            Ok(())
        }
        pub fn execute(
            &self,
            source_id: &str,
            call: PythonCall,
            cancellation: &CancellationToken,
        ) -> Result<Value, PythonUdsError> {
            validate_call(&call)?;
            if cancellation.is_cancelled() {
                return Err(PythonUdsError::Cancelled);
            }
            if call.timeout.is_zero() {
                return Err(PythonUdsError::Timeout);
            }
            let deadline = Instant::now()
                .checked_add(call.timeout.min(PYTHON_UDS_TIMEOUT))
                .ok_or(PythonUdsError::Timeout)?;
            let abort = Arc::new(AtomicBool::new(false));
            let ctx = PythonHostContext {
                cancellation: cancellation.clone(),
                deadline,
                abort: Arc::clone(&abort),
            };
            let id = self.inner.sequence.fetch_add(1, Ordering::Relaxed);
            let (slot, source, worker) = self.acquire(source_id, id, &ctx)?;
            let child = worker
                .as_ref()
                .map(|w| Arc::clone(&w.child))
                .unwrap_or_else(|| Arc::new(Mutex::new(None)));
            let killer = Arc::clone(&child);
            let running = Arc::new(Mutex::new(true));
            let (send, receive) = mpsc::sync_channel(1);
            let inner = Arc::clone(&self.inner);
            // The lease releases the slot even on an unwinding callback/failed protocol.
            let mut lease = Lease {
                inner: Arc::clone(&inner),
                slot,
                worker,
                abort: Arc::clone(&abort),
                running: Arc::clone(&running),
            };
            {
                let mut s = inner.state.lock().unwrap_or_else(|p| p.into_inner());
                if s.shutdown {
                    drop(s);
                    return Err(PythonUdsError::Shutdown);
                }
                s.slots[slot].control =
                    Some((Arc::clone(&child), Arc::clone(&abort), Arc::clone(&running)));
            }
            let thread_ctx = ctx.clone();
            thread::Builder::new()
                .name(format!("tvbox-py-uds-{slot}"))
                .stack_size(if cfg!(target_pointer_width = "64") {
                    512 * 1024
                } else {
                    256 * 1024
                })
                .spawn(move || {
                    let result = (|| {
                        if lease.worker.is_none() {
                            lease.worker = Some(spawn(&inner, child, &thread_ctx)?);
                        }
                        let Some(worker) = lease.worker.as_mut() else {
                            return Err(PythonUdsError::Process(
                                "Python worker was not created".into(),
                            ));
                        };
                        exchange(worker, &inner, &source, id, &call, &thread_ctx)
                    })();
                    if !matches!(
                        &result,
                        Ok(_)
                            | Err(PythonUdsError::Crawler(_))
                            | Err(PythonUdsError::Unsupported(_))
                    ) {
                        lease.worker.take();
                    }
                    drop(lease);
                    let _ = send.send(result);
                })
                .map_err(|e| PythonUdsError::Process(e.to_string()))?;
            loop {
                if let Err(error) = ctx.check() {
                    abort_call(&killer, &abort, &running);
                    return Err(error);
                }
                match receive.recv_timeout(
                    (deadline.saturating_duration_since(Instant::now()))
                        .min(Duration::from_millis(10)),
                ) {
                    Ok(result) => {
                        ctx.check()?;
                        return result;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        abort_call(&killer, &abort, &running);
                        return Err(PythonUdsError::Process(
                            "worker owner thread disconnected".into(),
                        ));
                    }
                }
            }
        }
        fn acquire(
            &self,
            source_id: &str,
            id: u64,
            ctx: &PythonHostContext,
        ) -> Result<(usize, PythonSource, Option<Worker>), PythonUdsError> {
            let mut s = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            if s.shutdown {
                return Err(PythonUdsError::Shutdown);
            }
            let registration = s
                .sources
                .get(source_id)
                .ok_or(PythonUdsError::UnknownSource)?;
            let (slot, source) = (registration.slot, registration.source.clone());
            if s.queue.len() >= MAX_PYTHON_UDS_PENDING {
                return Err(PythonUdsError::Busy);
            }
            s.queue.push_back((id, slot));
            loop {
                if s.shutdown {
                    s.queue.retain(|(n, _)| *n != id);
                    self.inner.changed.notify_all();
                    return Err(PythonUdsError::Shutdown);
                }
                if let Err(error) = ctx.check() {
                    s.queue.retain(|(n, _)| *n != id);
                    self.inner.changed.notify_all();
                    return Err(error);
                }
                if !s.slots[slot].active
                    && s.queue.iter().find(|(_, n)| *n == slot).map(|(n, _)| *n) == Some(id)
                {
                    s.queue.retain(|(n, _)| *n != id);
                    s.slots[slot].active = true;
                    return Ok((slot, source, s.slots[slot].worker.take()));
                }
                let (next, _) = self
                    .inner
                    .changed
                    .wait_timeout(s, Duration::from_millis(10))
                    .unwrap_or_else(|p| p.into_inner());
                s = next;
            }
        }
    }
    struct Lease {
        inner: Arc<Inner>,
        slot: usize,
        worker: Option<Worker>,
        abort: Arc<AtomicBool>,
        running: Arc<Mutex<bool>>,
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
            if self.abort.load(Ordering::Acquire) || thread::panicking() {
                self.worker.take();
            }
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.shutdown {
                self.worker.take();
            }
            *running = false; // A previous caller may no longer kill a child reused by a new call.
            state.slots[self.slot].worker = self.worker.take();
            state.slots[self.slot].control = None;
            state.slots[self.slot].active = false;
            self.inner.changed.notify_all();
        }
    }
    fn private_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), PythonUdsError> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut f| f.write_all(bytes))
            .map_err(io_error)
    }
    fn spawn(
        inner: &Inner,
        child: ChildHandle,
        ctx: &PythonHostContext,
    ) -> Result<Worker, PythonUdsError> {
        ctx.check()?;
        private_dir(&inner.config.app_directory)?;
        let mut random = [0u8; 32];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .map_err(io_error)?;
        let nonce: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = inner
            .config
            .app_directory
            .join(format!("py-{}", &nonce[..16]));
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(io_error)?;
        let directory = Directory(path.clone());
        let socket = path.join("s");
        if socket.as_os_str().as_encoded_bytes().len() > 103 {
            return Err(PythonUdsError::InvalidConfig(
                "UDS pathname too long (max 103 bytes)".into(),
            ));
        }
        private_file(&path.join("worker.py"), PYTHON_UDS_WORKER.as_bytes())?;
        private_file(&path.join("nonce"), nonce.as_bytes())?;
        let listener = UnixListener::bind(&socket).map_err(io_error)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(io_error)?;
        listener.set_nonblocking(true).map_err(io_error)?;
        let mut command = Command::new(&inner.config.interpreter);
        command
            .args(["-I", "-S", "-B"])
            .arg(path.join("worker.py"))
            .arg(&socket)
            .arg(path.join("nonce"))
            .env_clear()
            .current_dir(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        {
            let mut handle = child.lock().unwrap_or_else(|p| p.into_inner());
            ctx.check()?;
            *handle = Some(GuardedChild::spawn(&mut command).map_err(io_error)?);
        }
        // All paths after spawn are guarded, including bad/slow unauthenticated peers.
        let result = (|| loop {
            ctx.check()?;
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(true).map_err(io_error)?;
                    let mut hello_ctx = ctx.clone();
                    hello_ctx.deadline = ctx
                        .deadline
                        .min(Instant::now() + Duration::from_millis(200));
                    let hello = read_json(&mut stream, &hello_ctx, 4096);
                    let authenticated = hello
                        .as_ref()
                        .map(|v| {
                            v.get("v").and_then(Value::as_u64) == Some(1)
                                && v.get("kind").and_then(Value::as_str) == Some("hello")
                                && v.get("nonce").and_then(Value::as_str) == Some(nonce.as_str())
                                && v.as_object().map(|o| o.len()) == Some(3)
                        })
                        .unwrap_or(false);
                    if !authenticated {
                        continue;
                    }
                    fs::remove_file(path.join("nonce")).map_err(io_error)?;
                    write_json(
                        &mut stream,
                        &serde_json::json!({"v":1,"kind":"ready",
                            "capabilities":inner.capabilities.iter().map(|c| c.wire_name()).collect::<Vec<_>>(),
                            "paths":inner.config.dependency_paths}),
                        ctx,
                    )?;
                    return Ok(stream);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(io_error(e)),
            }
        })();
        match result {
            Ok(stream) => Ok(Worker {
                child,
                stream,
                _directory: directory,
                configured: HashSet::new(),
            }),
            Err(e) => {
                kill(&child);
                Err(e)
            }
        }
    }
    fn transfer(
        stream: &mut UnixStream,
        bytes: &mut [u8],
        write: bool,
        ctx: &PythonHostContext,
    ) -> Result<(), PythonUdsError> {
        let mut offset = 0;
        while offset < bytes.len() {
            ctx.check()?;
            let r = if write {
                stream.write(&bytes[offset..])
            } else {
                stream.read(&mut bytes[offset..])
            };
            match r {
                Ok(0) => return Err(PythonUdsError::Protocol("socket closed mid-frame".into())),
                Ok(n) => offset += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(io_error(e)),
            }
        }
        ctx.check()
    }
    fn write_json(
        stream: &mut UnixStream,
        value: &Value,
        ctx: &PythonHostContext,
    ) -> Result<(), PythonUdsError> {
        let mut body = encode(value)?;
        transfer(stream, &mut (body.len() as u32).to_be_bytes(), true, ctx)?;
        transfer(stream, &mut body, true, ctx)
    }
    fn read_json(
        stream: &mut UnixStream,
        ctx: &PythonHostContext,
        limit: usize,
    ) -> Result<Value, PythonUdsError> {
        let mut header = [0u8; 4];
        transfer(stream, &mut header, false, ctx)?;
        let size = u32::from_be_bytes(header) as usize;
        if size == 0 || size > limit {
            return Err(PythonUdsError::Limit("invalid frame length".into()));
        }
        let mut body = vec![0u8; size];
        transfer(stream, &mut body, false, ctx)?;
        let value =
            serde_json::from_slice(&body).map_err(|e| PythonUdsError::Protocol(e.to_string()))?;
        check_json(&value)?;
        Ok(value)
    }
    fn exchange(
        worker: &mut Worker,
        inner: &Inner,
        source: &PythonSource,
        id: u64,
        call: &PythonCall,
        ctx: &PythonHostContext,
    ) -> Result<Value, PythonUdsError> {
        if !worker.configured.contains(&source.source_id) {
            write_json(
                &mut worker.stream,
                &serde_json::json!({"v":1,"kind":"configure","id":id,"source":source_dto(source)}),
                ctx,
            )?;
            response(worker, inner, &source.source_id, id, ctx)?;
            worker.configured.insert(source.source_id.clone());
        }
        write_json(
            &mut worker.stream,
            &serde_json::json!({"v":1,"kind":"call","id":id,"source_id":source.source_id,
            "method":call.method.wire_name(),"args":call.args}),
            ctx,
        )?;
        response(worker, inner, &source.source_id, id, ctx)
    }
    fn response(
        worker: &mut Worker,
        inner: &Inner,
        source_id: &str,
        id: u64,
        ctx: &PythonHostContext,
    ) -> Result<Value, PythonUdsError> {
        let mut host_count = 0;
        loop {
            let value = read_json(&mut worker.stream, ctx, MAX_IPC_FRAME_BYTES)?;
            if value.get("v").and_then(Value::as_u64) != Some(1)
                || value.get("id").and_then(Value::as_u64) != Some(id)
            {
                return Err(PythonUdsError::Protocol(
                    "version/call identity mismatch".into(),
                ));
            }
            match value.get("kind").and_then(Value::as_str) {
                Some("result") => {
                    if value.get("ok").and_then(Value::as_bool) == Some(true) {
                        return value
                            .get("data")
                            .cloned()
                            .ok_or_else(|| PythonUdsError::Protocol("missing result data".into()));
                    }
                    let error = value
                        .get("error")
                        .and_then(Value::as_str)
                        .filter(|s| s.len() <= 4096)
                        .ok_or_else(|| PythonUdsError::Protocol("missing/big error".into()))?
                        .to_owned();
                    if value.get("protocol").and_then(Value::as_bool) == Some(true) {
                        return Err(PythonUdsError::Protocol(error));
                    }
                    return if value.get("unsupported").and_then(Value::as_bool) == Some(true) {
                        Err(PythonUdsError::Unsupported(error))
                    } else {
                        Err(PythonUdsError::Crawler(error))
                    };
                }
                Some("host") => {
                    host_count += 1;
                    if host_count > 128 {
                        return Err(PythonUdsError::Limit(
                            "128 host requests per operation".into(),
                        ));
                    }
                    let host_id = value
                        .get("host_id")
                        .and_then(Value::as_u64)
                        .filter(|n| *n == host_count)
                        .ok_or_else(|| {
                            PythonUdsError::Protocol("host request sequence mismatch".into())
                        })?;
                    let capability = value
                        .get("capability")
                        .and_then(Value::as_str)
                        .and_then(PythonCapability::parse)
                        .ok_or_else(|| {
                            PythonUdsError::Protocol("unknown host capability".into())
                        })?;
                    if !inner.capabilities.contains(&capability) {
                        return Err(PythonUdsError::Protocol(
                            "unadvertised host capability".into(),
                        ));
                    }
                    let payload = value
                        .get("payload")
                        .cloned()
                        .ok_or_else(|| PythonUdsError::Protocol("missing host payload".into()))?;
                    ctx.check()?;
                    let result = inner.host.request(
                        &PythonHostRequest {
                            source_id: source_id.to_owned(),
                            capability,
                            payload,
                        },
                        ctx,
                    );
                    ctx.check()?;
                    let reply = match result {
                        Ok(data) => {
                            serde_json::json!({"v":1,"kind":"hostResult","id":id,"host_id":host_id,"ok":true,"data":data})
                        }
                        Err(e) => {
                            serde_json::json!({"v":1,"kind":"hostResult","id":id,"host_id":host_id,"ok":false,"error":bounded_error(&e.to_string())})
                        }
                    };
                    write_json(&mut worker.stream, &reply, ctx)?;
                }
                _ => return Err(PythonUdsError::Protocol("unexpected message kind".into())),
            }
        }
    }
    fn bounded_error(error: &str) -> String {
        error.chars().take(1000).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn context() -> PythonHostContext {
            PythonHostContext {
                cancellation: CancellationToken::new(),
                deadline: Instant::now() + Duration::from_secs(1),
                abort: Arc::new(AtomicBool::new(false)),
            }
        }
        #[test]
        fn socket_frames_roundtrip_and_reject_oversize_header() {
            let (mut a, mut b) = UnixStream::pair().unwrap();
            a.set_nonblocking(true).unwrap();
            b.set_nonblocking(true).unwrap();
            write_json(&mut a, &serde_json::json!({"unicode":"中文"}), &context()).unwrap();
            assert_eq!(
                read_json(&mut b, &context(), MAX_IPC_FRAME_BYTES).unwrap()["unicode"],
                "中文"
            );
            a.write_all(&((MAX_IPC_FRAME_BYTES + 1) as u32).to_be_bytes())
                .unwrap();
            assert!(matches!(
                read_json(&mut b, &context(), MAX_IPC_FRAME_BYTES),
                Err(PythonUdsError::Limit(_))
            ));
        }
        #[test]
        fn cancelled_socket_does_not_wait_for_peer() {
            let (_, mut b) = UnixStream::pair().unwrap();
            b.set_nonblocking(true).unwrap();
            let c = context();
            c.cancellation.cancel();
            assert_eq!(read_json(&mut b, &c, 4096), Err(PythonUdsError::Cancelled));
        }
    }
}
#[cfg(unix)]
pub use platform::PythonUdsPool;

#[cfg(not(unix))]
#[derive(Clone)]
pub struct PythonUdsPool;
#[cfg(not(unix))]
impl PythonUdsPool {
    pub fn shutdown(&self) {}
    pub fn new(
        _: PythonUdsConfig,
        _: std::sync::Arc<dyn PythonHost>,
    ) -> Result<Self, PythonUdsError> {
        Err(PythonUdsError::UnsupportedPlatform)
    }
    pub fn register_source(&self, _: PythonSource) -> Result<(), PythonUdsError> {
        Err(PythonUdsError::UnsupportedPlatform)
    }
    pub fn remove_source(&self, _: &str) -> Result<(), PythonUdsError> {
        Err(PythonUdsError::UnsupportedPlatform)
    }
    pub fn execute(
        &self,
        _: &str,
        _: PythonCall,
        _: &CancellationToken,
    ) -> Result<Value, PythonUdsError> {
        Err(PythonUdsError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pyramid_signatures_are_not_coerced() {
        assert!(validate_call(&PythonCall::new(
            PythonMethod::Category,
            vec!["t".into(), "1".into(), true.into(), serde_json::json!({})]
        ))
        .is_ok());
        assert!(validate_call(&PythonCall::new(
            PythonMethod::Category,
            vec!["t".into(), 1.into(), true.into(), serde_json::json!({})]
        ))
        .is_err());
        assert!(validate_call(&PythonCall::new(
            PythonMethod::Search,
            vec!["q".into(), false.into()]
        ))
        .is_ok());
        assert!(validate_call(&PythonCall::new(
            PythonMethod::Detail,
            vec![serde_json::json!([1])]
        ))
        .is_err());
    }
    #[test]
    fn module_names_and_total_wire_size_are_bounded() {
        let mut s = PythonSource {
            source_id: "a".into(),
            module: PythonModule {
                name: "main".into(),
                code: "class Spider: pass".into(),
                extend: String::new(),
            },
            dependencies: vec![],
        };
        assert!(validate_source(&s).is_ok());
        s.dependencies.push(s.module.clone());
        assert!(validate_source(&s).is_err());
        s.dependencies.clear();
        s.module.name = "../escape".into();
        assert!(validate_source(&s).is_err());
        s.module.name = "main".into();
        s.module.code = "\0".repeat(MAX_PYTHON_UDS_MODULE_BYTES);
        assert!(matches!(validate_source(&s), Err(PythonUdsError::Limit(_))));
    }
    #[test]
    fn json_depth_and_nodes_are_bounded() {
        let mut v = Value::Null;
        for _ in 0..34 {
            v = Value::Array(vec![v]);
        }
        assert!(check_json(&v).is_err());
        assert!(check_json(&Value::Array(vec![Value::Null; 65536])).is_err());
    }
}
