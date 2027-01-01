//! Rust-owned Android JAR crawler runtime.
//!
//! The UI supplies an application Context, JavaVM and private data paths. Rust
//! owns admission, source identity, threads, JNI refs, DTOs and cache publication;
//! ART only loads/executes input DEX and the generated minimal Spider ABI.
//! Android >=26 is required. Input JARs must contain classes.dex (DexClassLoader
//! does not convert JVM .class files). External SDK dependencies (e.g. okhttp,
//! OkGo, org.jsoup, source helper classes) must be supplied as DEX/JAR inputs.
//! No app ClassLoader is used, and app-specific App/OkGoHelper classes are NOT
//! impersonated. Missing linkage/capabilities return errors.
//!
//! Java methods are blocking and cannot safely be killed. Cancellation fences
//! suppress stale results immediately; cancelByTag/destroy run on the same Rust
//! owner after the current call, never concurrently on the Spider. Drop requests
//! cleanup but does not join a stuck Java call. A process boundary is required
//! for a hard timeout on hostile/broken input code. This is not an Android
//! security sandbox: external bytecode runs with the app's OS permissions.
use crate::jar_sdk;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JObjectArray, JString, JValue};
use jni::{JNIEnv, JavaVM};
use md5::{Digest, Md5};
use serde_json::Value;
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_JAR_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_JAR_JSON_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_JAR_PROXY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JAR_WORKERS: usize = 3;
pub const MAX_JAR_PENDING: usize = 96;
pub const MAX_JAR_QUEUED_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_JAR_SOURCES: usize = 128;
const MAX_ITEMS: usize = 4096;
const MAX_REFS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JarError {
    Invalid(String),
    Io(String),
    Java(String),
    Json(String),
    MissingCapability(String),
    UnsupportedPlatform,
    QueueFull,
    TooManySources,
    Cancelled,
    Closed,
    Timeout,
}
impl fmt::Display for JarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "JAR 数据无效: {message}"),
            Self::Io(message) => write!(f, "JAR 文件访问失败: {message}"),
            Self::Java(message) => {
                let normalized = message.to_ascii_lowercase();
                if normalized.contains("verifyerror")
                    || normalized.contains("linkageerror")
                    || normalized.contains("noclassdeffounderror")
                    || normalized.contains("classnotfoundexception")
                {
                    write!(f, "JAR 字节码与当前 Android 运行时不兼容")
                } else if normalized.contains("outofmemoryerror") {
                    write!(f, "JAR 运行内存不足")
                } else {
                    let detail = message
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(240)
                        .collect::<String>();
                    if detail.is_empty() {
                        write!(f, "JAR Java 运行失败")
                    } else {
                        write!(f, "JAR Java 运行失败: {detail}")
                    }
                }
            }
            Self::Json(message) => write!(f, "JAR 返回数据无效: {message}"),
            Self::MissingCapability(name) => write!(f, "JAR 缺少功能: {name}"),
            Self::UnsupportedPlatform => write!(f, "当前 Android 版本不支持 JAR 来源"),
            Self::QueueFull => write!(f, "JAR 来源正忙，请稍后重试"),
            Self::TooManySources => write!(f, "JAR 来源数量已达到上限"),
            Self::Cancelled => write!(f, "JAR 调用已取消"),
            Self::Closed => write!(f, "JAR 运行时已关闭"),
            Self::Timeout => write!(f, "JAR 调用超时"),
        }
    }
}
impl std::error::Error for JarError {}
impl From<std::io::Error> for JarError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}
impl From<jni::errors::Error> for JarError {
    fn from(e: jni::errors::Error) -> Self {
        Self::Java(e.to_string())
    }
}

/// Parses the legacy URL;md5;hex suffix. MD5 is a consistency check, not trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JarReference {
    pub location: String,
    pub expected_md5: Option<String>,
}
impl JarReference {
    pub fn parse(value: &str) -> Result<Self, JarError> {
        if value.is_empty() || value.len() > 8192 || value.chars().any(char::is_control) {
            return Err(JarError::Invalid("JAR reference".into()));
        }
        let (location, expected) = value
            .split_once(";md5;")
            .map_or((value, None), |(u, m)| (u, Some(m.trim())));
        if location.is_empty() {
            return Err(JarError::Invalid("empty JAR location".into()));
        }
        let expected_md5 = match expected {
            None | Some("") => None,
            Some(s) if s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                Some(s.to_ascii_lowercase())
            }
            _ => {
                return Err(JarError::Invalid(
                    "MD5 must be 32 hexadecimal digits".into(),
                ))
            }
        };
        Ok(Self {
            location: location.into(),
            expected_md5,
        })
    }
}

/// Immutable, content-addressed cache artifact; constructed only by publication.
#[derive(Clone, Debug)]
pub struct JarArtifact {
    path: PathBuf,
    digest: String,
    reference: JarReference,
}
impl JarArtifact {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn md5(&self) -> &str {
        &self.digest
    }
    pub fn reference(&self) -> &JarReference {
        &self.reference
    }
    fn verify(&self) -> Result<(), JarError> {
        if digest_file(&self.path)? != self.digest {
            return Err(JarError::Invalid("cached JAR changed".into()));
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct JarCache {
    directory: PathBuf,
}
static STAGING_ID: AtomicU64 = AtomicU64::new(0);
fn digest_file(path: &Path) -> Result<String, JarError> {
    let mut f = File::open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_JAR_BYTES as u64 {
        return Err(JarError::Invalid("empty/oversized JAR".into()));
    }
    let mut digest = Md5::new();
    let mut buf = [0u8; 16384];
    let mut total = 0usize;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n;
        if total > MAX_JAR_BYTES {
            return Err(JarError::Invalid("oversized JAR".into()));
        }
        digest.update(&buf[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        // Windows requires clearing read-only before removing a failed stage.
        #[cfg(windows)]
        if let Ok(m) = fs::metadata(&self.0) {
            let mut p = m.permissions();
            p.set_readonly(false);
            let _ = fs::set_permissions(&self.0, p);
        }
        let _ = fs::remove_file(&self.0);
    }
}
impl JarCache {
    pub fn new(directory: impl Into<PathBuf>) -> Result<Self, JarError> {
        let directory = directory.into();
        if !directory.is_absolute() {
            return Err(JarError::Invalid(
                "absolute private cache path required".into(),
            ));
        }
        fs::create_dir_all(&directory)?;
        Ok(Self { directory })
    }
    /// Feed a Rust HTTP response body (or local file). The caller owns HTTP
    /// status/redirect/auth policy. This method streams with a 64MiB limit,
    /// verifies optional MD5, fsyncs and atomically renames a read-only stage.
    /// Never publishes a partial or mismatched module. No URL/key index is stored.
    pub fn publish(&self, reference: &str, mut input: impl Read) -> Result<JarArtifact, JarError> {
        let reference = JarReference::parse(reference)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let stage = Staging(self.directory.join(format!(
            "module-{}-{nonce}-{}.part",
            std::process::id(),
            STAGING_ID.fetch_add(1, Ordering::Relaxed)
        )));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage.0)?;
        let mut digest = Md5::new();
        let mut buf = [0; 16384];
        let mut total = 0usize;
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n;
            if total > MAX_JAR_BYTES {
                return Err(JarError::Invalid("oversized JAR".into()));
            }
            file.write_all(&buf[..n])?;
            digest.update(&buf[..n]);
        }
        if total == 0 {
            return Err(JarError::Invalid("empty JAR".into()));
        }
        let digest = format!("{:x}", digest.finalize());
        if reference
            .expected_md5
            .as_deref()
            .is_some_and(|m| m != digest)
        {
            return Err(JarError::Invalid("JAR MD5 mismatch".into()));
        }
        file.sync_all()?;
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)?;
        drop(file);
        let path = self.directory.join(format!("{digest}.jar"));
        if path.exists() && digest_file(&path)? == digest {
            // Same immutable artifact already published, including by another owner.
        } else {
            fs::rename(&stage.0, &path)?;
            #[cfg(unix)]
            File::open(&self.directory)?.sync_all()?;
        }
        Ok(JarArtifact {
            path,
            digest,
            reference,
        })
    }
    /// Reuse only an explicitly content-addressed, reverified artifact. The
    /// caller decides freshness when the subscription supplies no MD5.
    pub fn lookup(&self, reference: &str, digest: &str) -> Result<JarArtifact, JarError> {
        let reference = JarReference::parse(reference)?;
        if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(JarError::Invalid("cache digest".into()));
        }
        let digest = digest.to_ascii_lowercase();
        if reference
            .expected_md5
            .as_deref()
            .is_some_and(|m| m != digest)
        {
            return Err(JarError::Invalid("JAR MD5 mismatch".into()));
        }
        let artifact = JarArtifact {
            path: self.directory.join(format!("{digest}.jar")),
            digest,
            reference,
        };
        artifact.verify()?;
        Ok(artifact)
    }
}

/// Full source binding, not just a site key. namespace identifies a subscription
/// (use a stable subscription identifier, not a UI display name). The artifact
/// digest fences URL refreshes. key/api/ext/jar remain available unchanged.
#[derive(Clone, Debug)]
pub struct JarSource(Arc<SourceData>);
#[derive(Debug)]
struct SourceData {
    id: String,
    key: String,
    api: String,
    ext: Option<Value>,
    ext_text: String,
    jar: String,
    artifact: JarArtifact,
    class: String,
}
impl JarSource {
    pub fn new(
        namespace: &str,
        key: &str,
        api: &str,
        ext: Option<Value>,
        jar: &str,
        artifact: JarArtifact,
    ) -> Result<Self, JarError> {
        if namespace.is_empty()
            || namespace.len() > 8192
            || key.is_empty()
            || key.len() > 8192
            || api.len() > 8192
        {
            return Err(JarError::Invalid("source identity".into()));
        }
        let name = api.strip_prefix("csp_").unwrap_or(api);
        if name.is_empty()
            || !name.split('.').all(|part| {
                !part.is_empty()
                    && part.chars().enumerate().all(|(i, c)| {
                        c == '_' || c == '$' || c.is_alphabetic() || (i > 0 && c.is_ascii_digit())
                    })
            })
        {
            return Err(JarError::Invalid(
                "JAR API must be a Spider class name, not a URL".into(),
            ));
        }
        if !jar.is_empty() && JarReference::parse(jar)? != artifact.reference {
            return Err(JarError::Invalid(
                "source JAR does not match published artifact".into(),
            ));
        }
        let ext_text = match &ext {
            None => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(v) => serde_json::to_string(v).map_err(|e| JarError::Json(e.to_string()))?,
        };
        if ext_text.len() > MAX_JAR_JSON_BYTES {
            return Err(JarError::Invalid("source ext exceeds limit".into()));
        }
        let mut hash = Sha256::new();
        for item in [namespace, key, api, &ext_text, jar, &artifact.digest] {
            hash.update((item.len() as u64).to_le_bytes());
            hash.update(item.as_bytes());
        }
        // Distinguish string ext from an object serialized into the same text.
        hash.update([match ext {
            None => 0,
            Some(Value::String(_)) => 1,
            _ => 2,
        }]);
        let id = format!("{:x}", hash.finalize());
        let class = format!("com.github.catvod.spider.{name}");
        Ok(Self(Arc::new(SourceData {
            id,
            key: key.into(),
            api: api.into(),
            ext,
            ext_text,
            jar: jar.into(),
            artifact,
            class,
        })))
    }
    pub fn id(&self) -> &str {
        &self.0.id
    }
    pub fn key(&self) -> &str {
        &self.0.key
    }
    pub fn api(&self) -> &str {
        &self.0.api
    }
    pub fn ext(&self) -> Option<&Value> {
        self.0.ext.as_ref()
    }
    pub fn jar(&self) -> &str {
        &self.0.jar
    }
}

#[derive(Clone, Debug)]
pub enum JarCall {
    Init,
    Home {
        filter: bool,
    },
    HomeVideo,
    Category {
        tid: String,
        page: String,
        filter: bool,
        ext: BTreeMap<String, Value>,
    },
    Detail {
        ids: Vec<String>,
    },
    Search {
        keyword: String,
        quick: bool,
        page: Option<String>,
    },
    Player {
        flag: String,
        id: String,
        vip_flags: Vec<String>,
    },
    Live {
        url: String,
    },
    IsVideo {
        url: String,
    },
    ManualCheck,
    Proxy {
        params: BTreeMap<String, String>,
    },
    Cancel,
    Destroy,
}
#[derive(Clone, Debug, PartialEq)]
pub enum JarOutput {
    Unit,
    Json(Value),
    Bool(bool),
    /// liveContent can return a playlist or JSON; preserve both possibilities.
    Live {
        text: String,
        json: Option<Value>,
    },
    Proxy(JarProxy),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JarProxy {
    pub status: u16,
    pub mime: String,
    pub body: Vec<u8>,
    pub headers: BTreeMap<String, String>,
}
impl JarCall {
    fn bytes(&self) -> Result<usize, JarError> {
        let mut n = 0usize;
        let mut add = |s: &str| {
            n = n.saturating_add(s.len());
        };
        match self {
            Self::Category { tid, page, ext, .. } => {
                if ext.len() > MAX_ITEMS {
                    return Err(JarError::Invalid("too many category filters".into()));
                }
                add(tid);
                add(page);
                for (k, v) in ext {
                    add(k);
                    add(&ext_value(v)?);
                }
            }
            Self::Detail { ids } | Self::Player { vip_flags: ids, .. } => {
                if ids.len() > MAX_ITEMS {
                    return Err(JarError::Invalid("too many IDs/flags".into()));
                }
                for id in ids {
                    add(id);
                }
                if let Self::Player { flag, id, .. } = self {
                    add(flag);
                    add(id);
                }
            }
            Self::Search { keyword, page, .. } => {
                add(keyword);
                if let Some(page) = page {
                    add(page);
                }
            }
            Self::Live { url } | Self::IsVideo { url } => add(url),
            Self::Proxy { params } => {
                if params.len() > MAX_ITEMS {
                    return Err(JarError::Invalid("too many proxy parameters".into()));
                }
                for (k, v) in params {
                    add(k);
                    add(v);
                }
            }
            _ => {}
        }
        if n > MAX_JAR_JSON_BYTES {
            return Err(JarError::Invalid("request exceeds limit".into()));
        }
        Ok(n + 256)
    }
}
fn ext_value(value: &Value) -> Result<String, JarError> {
    match value {
        Value::String(s) => Ok(s.clone()),
        v => serde_json::to_string(v).map_err(|e| JarError::Json(e.to_string())),
    }
}

/// Captured on the UI JNI entry, then cloned as GlobalRefs to Rust owners. Pass
/// an application context (not Activity), and absolute private Android paths.
/// dependency_modules are *external input* DEX/JARs containing non-framework SDK
/// classes; they load below the generated Spider and cannot depend on it.
#[derive(Clone)]
pub struct JarPlatform {
    vm: Arc<JavaVM>,
    context: GlobalRef,
    optimized: PathBuf,
    dependencies: Vec<JarArtifact>,
}
impl JarPlatform {
    pub fn new(
        vm: Arc<JavaVM>,
        env: &mut JNIEnv<'_>,
        application_context: &JObject<'_>,
        optimized_directory: impl Into<PathBuf>,
        dependency_modules: Vec<JarArtifact>,
    ) -> Result<Self, JarError> {
        if !cfg!(target_os = "android") {
            return Err(JarError::UnsupportedPlatform);
        }
        if application_context.is_null() || dependency_modules.len() > 32 {
            return Err(JarError::Invalid(
                "application context/dependency count".into(),
            ));
        }
        let actual_vm = env.get_java_vm()?;
        if actual_vm.get_java_vm_pointer() != vm.get_java_vm_pointer() {
            return Err(JarError::Invalid("context VM mismatch".into()));
        }
        let optimized = optimized_directory.into();
        if !optimized.is_absolute() {
            return Err(JarError::Invalid("absolute dex directory required".into()));
        }
        fs::create_dir_all(&optimized)?;
        if !checked(env, |e| {
            e.is_instance_of(application_context, "android/content/Context")
        })? {
            return Err(JarError::Invalid(
                "platform context is not an Android Context".into(),
            ));
        }
        let app = checked(env, |e| {
            e.call_method(
                application_context,
                "getApplicationContext",
                "()Landroid/content/Context;",
                &[],
            )
        })?
        .l()?;
        if app.is_null() {
            return Err(JarError::Invalid("application context unavailable".into()));
        }
        let context = checked(env, |e| e.new_global_ref(&app))?;
        checked(env, |e| e.delete_local_ref(app))?;
        Ok(Self {
            vm,
            context,
            optimized,
            dependencies: dependency_modules,
        })
    }
}

struct Budget {
    pending: AtomicUsize,
    bytes: AtomicUsize,
    stopped: AtomicBool,
    generation: AtomicU64,
    owners: AtomicUsize,
}
struct OwnerLifetime(Arc<Budget>);
impl Drop for OwnerLifetime {
    fn drop(&mut self) {
        self.0.owners.fetch_sub(1, Ordering::AcqRel);
    }
}
struct Permit {
    budget: Arc<Budget>,
    bytes: usize,
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.budget.pending.fetch_sub(1, Ordering::AcqRel);
        self.budget.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
fn reserve(counter: &AtomicUsize, amount: usize, maximum: usize) -> bool {
    let mut old = counter.load(Ordering::Acquire);
    loop {
        let Some(next) = old.checked_add(amount).filter(|n| *n <= maximum) else {
            return false;
        };
        match counter.compare_exchange_weak(old, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(now) => old = now,
        }
    }
}
struct Job {
    source: JarSource,
    call: JarCall,
    generation: u64,
    epoch: u64,
    source_epoch: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    reply: SyncSender<Result<JarOutput, JarError>>,
    permit: Permit,
}
impl Job {
    fn must_execute(&self) -> bool {
        matches!(self.call, JarCall::Cancel | JarCall::Destroy) || !self.stale()
    }
    fn stale(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self.permit.budget.stopped.load(Ordering::Acquire)
            || self.generation != self.permit.budget.generation.load(Ordering::Acquire)
            || self.epoch != self.source_epoch.load(Ordering::Acquire)
    }
}
/// Receives exactly one fenced result. Timeout is a wait bound, not a Java kill.
pub struct JarTicket {
    receiver: Receiver<Result<JarOutput, JarError>>,
    cancelled: Arc<AtomicBool>,
    budget: Arc<Budget>,
    generation: u64,
    source_epoch: Arc<AtomicU64>,
    epoch: u64,
}
impl JarTicket {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    fn stale(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self.budget.stopped.load(Ordering::Acquire)
            || self.generation != self.budget.generation.load(Ordering::Acquire)
            || self.epoch != self.source_epoch.load(Ordering::Acquire)
    }
    fn fence(&self, result: Result<JarOutput, JarError>) -> Result<JarOutput, JarError> {
        if self.stale() {
            Err(JarError::Cancelled)
        } else {
            result
        }
    }
    fn wait(&self, timeout: Option<Duration>) -> Result<JarOutput, JarError> {
        let start = Instant::now();
        loop {
            if self.stale() {
                return Err(JarError::Cancelled);
            }
            let remaining = timeout.map(|t| t.saturating_sub(start.elapsed()));
            if remaining == Some(Duration::ZERO) {
                return self.try_recv()?.ok_or(JarError::Timeout);
            }
            let interval = remaining
                .unwrap_or(Duration::from_millis(20))
                .min(Duration::from_millis(20));
            match self.receiver.recv_timeout(interval) {
                Ok(result) => return self.fence(result),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return self.fence(Err(JarError::Closed))
                }
            }
        }
    }
    /// Cancellation is observed even while external Java remains blocked.
    pub fn recv(&self) -> Result<JarOutput, JarError> {
        self.wait(None)
    }
    pub fn recv_timeout(&self, timeout: Duration) -> Result<JarOutput, JarError> {
        self.wait(Some(timeout))
    }
    pub fn try_recv(&self) -> Result<Option<JarOutput>, JarError> {
        if self.stale() {
            return Err(JarError::Cancelled);
        }
        match self.receiver.try_recv() {
            Ok(r) => self.fence(r).map(Some),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            _ => self.fence(Err(JarError::Closed)).map(Some),
        }
    }
}
impl Drop for JarTicket {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Fixed, bounded Rust worker pool. A full source identity always hashes to the
/// same owner; calls are FIFO per owner and same-source instances never overlap.
/// Cross-source parallelism exists across owners (up to three). Java never
/// schedules app tasks. Result delivery uses one-slot channels, not callbacks on
/// UI/Java executors. Workers attach to the supplied VM and release refs attached.
pub struct JarPool {
    senders: Vec<SyncSender<Job>>,
    workers: Vec<JoinHandle<()>>,
    budget: Arc<Budget>,
    epochs: Mutex<HashMap<String, Arc<AtomicU64>>>,
    admission: Mutex<()>,
}
impl JarPool {
    pub fn new(platform: JarPlatform, workers: usize) -> Result<Self, JarError> {
        if !cfg!(target_os = "android") {
            return Err(JarError::UnsupportedPlatform);
        }
        if !(1..=MAX_JAR_WORKERS).contains(&workers) {
            return Err(JarError::Invalid("worker count must be 1..=3".into()));
        }
        let budget = Arc::new(Budget {
            pending: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            owners: AtomicUsize::new(0),
        });
        let mut pool = Self {
            senders: Vec::new(),
            workers: Vec::new(),
            budget,
            epochs: Mutex::new(HashMap::new()),
            admission: Mutex::new(()),
        };
        for i in 0..workers {
            let (sender, receiver) = mpsc::sync_channel(MAX_JAR_PENDING / workers);
            let vm = platform.vm.clone();
            let context = platform.context.clone();
            let optimized = platform.optimized.clone();
            let dependencies = platform.dependencies.clone();
            pool.budget.owners.fetch_add(1, Ordering::AcqRel);
            let lifetime = OwnerLifetime(pool.budget.clone());
            let handle = thread::Builder::new()
                .name(format!("tvbox-jar-{i}"))
                .stack_size(1024 * 1024)
                .spawn(move || {
                    run_owner(vm, context, optimized, dependencies, receiver);
                    drop(lifetime);
                })?;
            pool.senders.push(sender);
            pool.workers.push(handle);
        }
        Ok(pool)
    }
    pub fn generation(&self) -> u64 {
        self.budget.generation.load(Ordering::Acquire)
    }
    /// Monotonic generation fence. Does not discard source SDK state.
    pub fn advance_generation(&self, generation: u64) -> Result<(), JarError> {
        let mut old = self.generation();
        loop {
            if generation < old {
                return Err(JarError::Invalid("generation must not decrease".into()));
            }
            match self.budget.generation.compare_exchange_weak(
                old,
                generation,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(now) => old = now,
            }
        }
    }
    fn epoch(&self, source: &JarSource) -> Result<Arc<AtomicU64>, JarError> {
        let mut epochs = self.epochs.lock().map_err(|_| JarError::Closed)?;
        if let Some(e) = epochs.get(source.id()) {
            return Ok(e.clone());
        }
        if epochs.len() >= MAX_JAR_SOURCES {
            return Err(JarError::TooManySources);
        }
        let e = Arc::new(AtomicU64::new(0));
        epochs.insert(source.id().into(), e.clone());
        Ok(e)
    }
    /// Cancellation fences outstanding/queued results even if the Java method is
    /// stuck. The returned ticket runs actual cancelByTag on its owner. QueueFull
    /// means the fence succeeded but the lifecycle call could not be queued.
    pub fn cancel_source(&self, source: JarSource) -> Result<JarTicket, JarError> {
        self.submit(source, self.generation(), JarCall::Cancel)
    }
    pub fn submit(
        &self,
        source: JarSource,
        generation: u64,
        call: JarCall,
    ) -> Result<JarTicket, JarError> {
        if self.budget.stopped.load(Ordering::Acquire) {
            return Err(JarError::Closed);
        }
        if generation != self.generation() {
            return Err(JarError::Cancelled);
        }
        let _admission = self.admission.lock().map_err(|_| JarError::Closed)?;
        let source_epoch = self.epoch(&source)?;
        // Fence cancellation/destruction before admission, even when the owner
        // queue is full. Future calls use the new epoch and remain ordered.
        if matches!(call, JarCall::Cancel | JarCall::Destroy) {
            source_epoch.fetch_add(1, Ordering::AcqRel);
        }
        let epoch = source_epoch.load(Ordering::Acquire);
        let bytes = call
            .bytes()?
            .checked_add(source.0.ext_text.len())
            .ok_or_else(|| JarError::Invalid("request bytes".into()))?;
        if !reserve(&self.budget.pending, 1, MAX_JAR_PENDING) {
            return Err(JarError::QueueFull);
        }
        if !reserve(&self.budget.bytes, bytes, MAX_JAR_QUEUED_BYTES) {
            self.budget.pending.fetch_sub(1, Ordering::AcqRel);
            return Err(JarError::QueueFull);
        }
        let permit = Permit {
            budget: self.budget.clone(),
            bytes,
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let (reply, receiver) = mpsc::sync_channel(1);
        let shard_key = source
            .id()
            .get(..16)
            .ok_or_else(|| JarError::Invalid("source identity digest".into()))?;
        let shard = u64::from_str_radix(shard_key, 16)
            .map_err(|_| JarError::Invalid("source identity digest".into()))?
            as usize
            % self.senders.len();
        let job = Job {
            source,
            call,
            generation,
            epoch,
            source_epoch: source_epoch.clone(),
            cancelled: cancelled.clone(),
            reply,
            permit,
        };
        self.senders[shard].try_send(job).map_err(|e| match e {
            TrySendError::Full(_) => JarError::QueueFull,
            TrySendError::Disconnected(_) => JarError::Closed,
        })?;
        Ok(JarTicket {
            receiver,
            cancelled,
            budget: self.budget.clone(),
            generation,
            source_epoch,
            epoch,
        })
    }
    /// Disk eviction is safe only after close + is_drained for every pool using
    /// the artifact (Drop/close alone cannot kill a blocked Java method). Source
    /// destroy releases its object and its last-used module loader; other source
    /// instances retain shared loaders until destruction or owner shutdown.
    /// No global recentJarKey: proxies use their explicit source.
    pub fn close(&mut self) {
        self.budget.stopped.store(true, Ordering::Release);
        self.senders.clear();
        self.workers.clear();
    }
    /// True only once all owner cleanup and VM detach completed. False may stay
    /// false forever if input bytecode blocks; do not evict its in-use artifacts.
    pub fn is_drained(&self) -> bool {
        self.budget.stopped.load(Ordering::Acquire)
            && self.budget.owners.load(Ordering::Acquire) == 0
    }
}
impl Drop for JarPool {
    fn drop(&mut self) {
        self.close();
    }
}

fn checked<'local, T>(
    env: &mut JNIEnv<'local>,
    f: impl FnOnce(&mut JNIEnv<'local>) -> jni::errors::Result<T>,
) -> Result<T, JarError> {
    match f(env) {
        Ok(v) => Ok(v),
        Err(e) => Err(java_error(env, e)),
    }
}
fn java_error(env: &mut JNIEnv<'_>, e: jni::errors::Error) -> JarError {
    if env.exception_check().unwrap_or(false) {
        if let Ok(exception) = env.exception_occurred() {
            let _ = env.exception_clear();
            let message = env
                .call_method(&exception, "toString", "()Ljava/lang/String;", &[])
                .and_then(|v| v.l())
                .ok()
                .and_then(|s| java_string(env, s, 2048).ok());
            let _ = env.exception_clear();
            if let Some(message) = message {
                log_java_error(&message);
                return JarError::Java(sanitize_java_error(&message));
            }
        }
        let _ = env.exception_clear();
    }
    let message = e.to_string();
    log_java_error(&message);
    JarError::Java(sanitize_java_error(&message))
}
#[cfg(target_os = "android")]
fn log_java_error(message: &str) {
    use std::ffi::CString;
    unsafe extern "C" {
        fn __android_log_print(priority: i32, tag: *const i8, format: *const i8, ...) -> i32;
    }
    let Ok(tag) = CString::new("TVBox-JAR") else {
        return;
    };
    let Ok(message) = CString::new(message.replace('\0', " ")) else {
        return;
    };
    let Ok(format) = CString::new("%s") else {
        return;
    };
    unsafe {
        __android_log_print(
            6,
            tag.as_ptr() as *const i8,
            format.as_ptr() as *const i8,
            message.as_ptr() as *const i8,
        );
    }
}
#[cfg(not(target_os = "android"))]
fn log_java_error(_message: &str) {}
/// ART error text can contain private cache paths and huge verifier dumps.
/// Keep the actionable class loading category while preventing those details
/// from reaching the UI or management endpoint.
fn sanitize_java_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("verifyerror") || lower.contains("classformaterror") {
        return "JAR 字节码校验失败".into();
    }
    if lower.contains("noclassdeffounderror") || lower.contains("classnotfoundexception") {
        return "JAR 依赖类缺失".into();
    }
    if lower.contains("dexload") || lower.contains("invalid dex") {
        return "JAR DEX 加载失败".into();
    }
    if lower.contains("unsatisfiedlinkerror") || lower.contains("couldn't find \"lib") {
        return "JAR 原生库加载失败".into();
    }
    if lower.contains("exceptionininitializererror") {
        return "JAR 初始化失败".into();
    }
    if lower.contains("securityexception") || lower.contains("permission denied") {
        return "JAR 权限不足".into();
    }
    message
        .chars()
        .take(512)
        .collect::<String>()
        .replace('\\', "/")
}
fn java_string(env: &mut JNIEnv<'_>, value: JObject<'_>, limit: usize) -> Result<String, JarError> {
    if value.is_null() {
        return Err(JarError::Invalid("null Java string".into()));
    }
    if !checked(env, |e| e.is_instance_of(&value, "java/lang/String"))? {
        return Err(JarError::Invalid("expected Java String".into()));
    }
    let len = checked(env, |e| e.call_method(&value, "length", "()I", &[]))?.i()?;
    if len < 0 || len as usize > limit {
        return Err(JarError::Invalid("Java string exceeds limit".into()));
    }
    let string = JString::from(value);
    let text: String = checked(env, |e| e.get_string(&string))?.into();
    if text.len() > limit {
        return Err(JarError::Invalid("Java UTF-8 string exceeds limit".into()));
    }
    Ok(text)
}
fn class_name(env: &mut JNIEnv<'_>, class: &JObject<'_>) -> Result<String, JarError> {
    let s = checked(env, |e| {
        e.call_method(class, "getName", "()Ljava/lang/String;", &[])
    })?
    .l()?;
    java_string(env, s, 1024)
}
fn load_class<'l>(
    env: &mut JNIEnv<'l>,
    loader: &JObject<'_>,
    name: &str,
) -> Result<JClass<'l>, JarError> {
    let name = checked(env, |e| e.new_string(name))?;
    Ok(JClass::from(
        checked(env, |e| {
            e.call_method(
                loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(name.as_ref())],
            )
        })?
        .l()?,
    ))
}
fn optional_class<'l>(
    env: &mut JNIEnv<'l>,
    loader: &JObject<'_>,
    name: &str,
) -> Result<Option<JClass<'l>>, JarError> {
    let name = checked(env, |e| e.new_string(name))?;
    match env.call_method(
        loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
        &[JValue::Object(name.as_ref())],
    ) {
        Ok(v) => Ok(Some(JClass::from(v.l()?))),
        Err(e) => {
            if clear_if_exception(env, "java/lang/ClassNotFoundException")? {
                Ok(None)
            } else {
                Err(java_error(env, e))
            }
        }
    }
}
// Compare JNI method IDs, rather than Class.getMethods(): reflection eagerly
// resolves every return type, including optional safeDns' okhttp3.Dns. JNI
// lookup resolves only the requested signature. Inherited methods retain their
// base JMethodID; overrides (including intermediate subclasses) have another ID.
fn method_owner(
    env: &mut JNIEnv<'_>,
    class: &JObject<'_>,
    name: &str,
    parameters: &[&str],
) -> Result<Option<String>, JarError> {
    let mut signature = String::from("(");
    for p in parameters {
        if *p == "boolean" {
            signature.push('Z');
        } else {
            signature.push('L');
            signature.push_str(&p.replace('.', "/"));
            signature.push(';');
        }
    }
    signature.push(')');
    signature.push_str(match name {
        "isVideoFormat" | "manualVideoCheck" => "Z",
        "proxyLocal" => "[Ljava/lang/Object;",
        _ => "Ljava/lang/String;",
    });
    let local_class = JClass::from(checked(env, |e| e.new_local_ref(class))?);
    let id = match env.get_method_id(&local_class, name, &signature) {
        Ok(id) => id,
        Err(error) => {
            if clear_if_exception(env, "java/lang/NoSuchMethodError")? {
                return Ok(None);
            }
            return Err(java_error(env, error));
        }
    };
    let mut current = checked(env, |e| e.new_local_ref(class))?;
    for _ in 0..128 {
        if current.is_null() {
            break;
        }
        if class_name(env, &current)? == jar_sdk::SPIDER {
            let base = JClass::from(current);
            let base_id = match env.get_method_id(&base, name, &signature) {
                Ok(id) => Some(id),
                Err(error) => {
                    if clear_if_exception(env, "java/lang/NoSuchMethodError")? {
                        None
                    } else {
                        return Err(java_error(env, error));
                    }
                }
            };
            return Ok(Some(
                if base_id.is_some_and(|base| base.into_raw() == id.into_raw()) {
                    jar_sdk::SPIDER.into()
                } else {
                    "source override".into()
                },
            ));
        }
        let parent = checked(env, |e| {
            e.call_method(&current, "getSuperclass", "()Ljava/lang/Class;", &[])
        })?
        .l()?;
        checked(env, |e| e.delete_local_ref(current))?;
        current = parent;
    }
    Err(JarError::Invalid(
        "Spider base not found in bounded hierarchy".into(),
    ))
}
fn clear_if_exception(env: &mut JNIEnv<'_>, kind: &str) -> Result<bool, JarError> {
    if !env.exception_check()? {
        return Ok(false);
    }
    let exception = env.exception_occurred()?;
    env.exception_clear()?;
    let matches = checked(env, |e| e.is_instance_of(&exception, kind))?;
    if !matches {
        env.throw(exception)?;
    }
    Ok(matches)
}
fn require_override(
    env: &mut JNIEnv<'_>,
    object: &JObject<'_>,
    name: &str,
    params: &[&str],
) -> Result<(), JarError> {
    let class = checked(env, |e| {
        e.call_method(object, "getClass", "()Ljava/lang/Class;", &[])
    })?
    .l()?;
    match method_owner(env, &class, name, params)? {
        Some(owner) if owner != jar_sdk::SPIDER => Ok(()),
        _ => Err(JarError::MissingCapability(name.into())),
    }
}
fn java_list<'l>(env: &mut JNIEnv<'l>, values: &[String]) -> Result<JObject<'l>, JarError> {
    let list = checked(env, |e| {
        e.new_object(
            "java/util/ArrayList",
            "(I)V",
            &[JValue::Int(values.len() as i32)],
        )
    })?;
    for value in values {
        let s = checked(env, |e| e.new_string(value))?;
        checked(env, |e| {
            e.call_method(
                &list,
                "add",
                "(Ljava/lang/Object;)Z",
                &[JValue::Object(s.as_ref())],
            )
        })?;
        checked(env, |e| e.delete_local_ref(s))?;
    }
    Ok(list)
}
fn java_map<'l>(
    env: &mut JNIEnv<'l>,
    values: impl IntoIterator<Item = (String, String)>,
) -> Result<JObject<'l>, JarError> {
    let map = checked(env, |e| e.new_object("java/util/HashMap", "()V", &[]))?;
    for (key, value) in values {
        let k = checked(env, |e| e.new_string(key))?;
        let v = checked(env, |e| e.new_string(value))?;
        let previous = checked(env, |e| {
            e.call_method(
                &map,
                "put",
                "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
                &[JValue::Object(k.as_ref()), JValue::Object(v.as_ref())],
            )
        })?
        .l()?;
        checked(env, |e| e.delete_local_ref(previous))?;
        checked(env, |e| e.delete_local_ref(k))?;
        checked(env, |e| e.delete_local_ref(v))?;
    }
    Ok(map)
}
fn dex_loader(
    env: &mut JNIEnv<'_>,
    paths: &str,
    optimized: &Path,
    parent: &JObject<'_>,
) -> Result<GlobalRef, JarError> {
    let path = checked(env, |e| e.new_string(paths))?;
    let optimized = checked(env, |e| {
        e.new_string(
            optimized
                .to_str()
                .ok_or(jni::errors::Error::NullPtr("dex path"))?,
        )
    })?;
    let null = JObject::null();
    let loader = checked(env, |e| {
        e.new_object(
            "dalvik/system/DexClassLoader",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/ClassLoader;)V",
            &[
                JValue::Object(path.as_ref()),
                JValue::Object(optimized.as_ref()),
                JValue::Object(&null),
                JValue::Object(parent),
            ],
        )
    })?;
    checked(env, |e| e.new_global_ref(&loader))
}
fn artifact_optimized_directory(root: &Path, digest: &str) -> Result<PathBuf, JarError> {
    if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(JarError::Invalid("JAR digest".into()));
    }
    let directory = root.join(digest.to_ascii_lowercase());
    fs::create_dir_all(&directory).map_err(JarError::from)?;
    Ok(directory)
}
fn thread_context(env: &mut JNIEnv<'_>, loader: &JObject<'_>) -> Result<(), JarError> {
    let thread = checked(env, |e| {
        e.call_static_method(
            "java/lang/Thread",
            "currentThread",
            "()Ljava/lang/Thread;",
            &[],
        )
    })?
    .l()?;
    checked(env, |e| {
        e.call_method(
            &thread,
            "setContextClassLoader",
            "(Ljava/lang/ClassLoader;)V",
            &[JValue::Object(loader)],
        )
    })?;
    Ok(())
}

/// FanTaiHard's guarded spiders use a small JNI library from the JAR. Android's
/// `DexClassLoader` does not consistently expose ZIP resources on every vendor
/// runtime, so copy the library through the loader and call `System.load`
/// before `Init.init` triggers `DexNative` class initialization. Missing
/// resources are allowed for ordinary JAR spiders that do not use this guard.
fn ensure_guard_library(
    env: &mut JNIEnv<'_>,
    loader: &JObject<'_>,
    output: &Path,
) -> Result<bool, JarError> {
    let names = if cfg!(target_pointer_width = "64") {
        ["assets/ftyguard_v8.so", "assets/ftyguard_v7.so"]
    } else {
        ["assets/ftyguard_v7.so", "assets/ftyguard_v8.so"]
    };
    for resource_name in names {
        let name = checked(env, |e| e.new_string(resource_name))?;
        let stream = match env.call_method(
            loader,
            "getResourceAsStream",
            "(Ljava/lang/String;)Ljava/io/InputStream;",
            &[JValue::Object(name.as_ref())],
        ) {
            Ok(value) => value.l()?,
            Err(error) => {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                log_android(&format!(
                    "guard resource lookup failed: {resource_name}: {error}"
                ));
                continue;
            }
        };
        if stream.is_null() {
            continue;
        }
        let output_text = output
            .to_str()
            .ok_or_else(|| JarError::Invalid("guard library path".into()))?;
        let cached = output
            .metadata()
            .ok()
            .is_some_and(|metadata| metadata.is_file() && metadata.len() > 0);
        if !cached {
            let _ = fs::remove_file(output);
            let output_name = checked(env, |e| e.new_string(output_text))?;
            let output_stream = checked(env, |e| {
                e.new_object(
                    "java/io/FileOutputStream",
                    "(Ljava/lang/String;)V",
                    &[JValue::Object(output_name.as_ref())],
                )
            })?;
            let buffer = checked(env, |e| e.new_byte_array(64 * 1024))?;
            loop {
                let count = checked(env, |e| {
                    e.call_method(&stream, "read", "([B)I", &[JValue::Object(buffer.as_ref())])
                })?
                .i()?;
                if count < 0 {
                    break;
                }
                if count == 0 {
                    continue;
                }
                checked(env, |e| {
                    e.call_method(
                        &output_stream,
                        "write",
                        "([BII)V",
                        &[
                            JValue::Object(buffer.as_ref()),
                            JValue::Int(0),
                            JValue::Int(count),
                        ],
                    )
                })?;
            }
            checked(env, |e| e.call_method(&output_stream, "close", "()V", &[]))?;
        }
        checked(env, |e| e.call_method(&stream, "close", "()V", &[]))?;
        let path = checked(env, |e| e.new_string(output_text))?;
        match env.call_static_method(
            "java/lang/System",
            "load",
            "(Ljava/lang/String;)V",
            &[JValue::Object(path.as_ref())],
        ) {
            Ok(_) => {
                log_android(&format!("guard library loaded: {resource_name}"));
                return Ok(true);
            }
            Err(error) => {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                log_android(&format!(
                    "guard library load failed: {resource_name}: {error}"
                ));
                let _ = fs::remove_file(output);
            }
        }
    }
    Ok(false)
}

#[cfg(target_os = "android")]
fn log_loader_state(env: &mut JNIEnv<'_>, loader: &JObject<'_>, init: Option<&JClass<'_>>) {
    let mut resource = |name: &str| -> &'static str {
        let Ok(name) = env.new_string(name) else {
            return "error";
        };
        let result = env.call_method(
            loader,
            "getResourceAsStream",
            "(Ljava/lang/String;)Ljava/io/InputStream;",
            &[JValue::Object(name.as_ref())],
        );
        match result {
            Ok(value) => match value.l() {
                Ok(stream) if !stream.is_null() => {
                    let _ = env.call_method(&stream, "close", "()V", &[]);
                    "present"
                }
                _ => "missing",
            },
            Err(_) => {
                let _ = env.exception_clear();
                "error"
            }
        }
    };
    let init_state = init.map_or("missing", |_| "present");
    let v8 = resource("assets/ftyguard_v8.so");
    let v7 = resource("assets/ftyguard_v7.so");
    log_android(&format!(
        "module loader init={init_state} ftyguard_v8={v8} ftyguard_v7={v7}"
    ));
}

#[cfg(not(target_os = "android"))]
fn log_loader_state(_env: &mut JNIEnv<'_>, _loader: &JObject<'_>, _init: Option<&JClass<'_>>) {}

#[cfg(target_os = "android")]
fn log_android(message: &str) {
    use std::ffi::CString;
    unsafe extern "C" {
        fn __android_log_print(priority: i32, tag: *const i8, format: *const i8, ...) -> i32;
    }
    let Ok(tag) = CString::new("TVBox-JAR") else {
        return;
    };
    let Ok(format) = CString::new("%s") else {
        return;
    };
    let Ok(message) = CString::new(message.replace('\0', " ")) else {
        return;
    };
    unsafe {
        __android_log_print(
            4,
            tag.as_ptr() as *const i8,
            format.as_ptr() as *const i8,
            message.as_ptr() as *const i8,
        );
    }
}

#[cfg(not(target_os = "android"))]
fn log_android(_message: &str) {}
struct Module {
    loader: GlobalRef,
}
struct Instance {
    object: GlobalRef,
    module: String,
}
struct Owner {
    context: GlobalRef,
    sdk: GlobalRef,
    boot: GlobalRef,
    _buffer: GlobalRef,
    optimized: PathBuf,
    modules: HashMap<String, Module>,
    instances: HashMap<String, Instance>,
}
impl Owner {
    fn new(
        env: &mut JNIEnv<'_>,
        context: GlobalRef,
        optimized: PathBuf,
        dependencies: &[JarArtifact],
    ) -> Result<Self, JarError> {
        let api = checked(env, |e| {
            e.get_static_field("android/os/Build$VERSION", "SDK_INT", "I")
        })?
        .i()?;
        if api < 26 {
            return Err(JarError::UnsupportedPlatform);
        }
        // System loader's parent is the Android BootClassLoader, never app Java.
        let system = checked(env, |e| {
            e.call_static_method(
                "java/lang/ClassLoader",
                "getSystemClassLoader",
                "()Ljava/lang/ClassLoader;",
                &[],
            )
        })?
        .l()?;
        let boot = checked(env, |e| {
            e.call_method(&system, "getParent", "()Ljava/lang/ClassLoader;", &[])
        })?
        .l()?;
        if boot.is_null() {
            return Err(JarError::Invalid(
                "Android boot class loader unavailable".into(),
            ));
        }
        let dependency_loader = if dependencies.is_empty() {
            checked(env, |e| e.new_global_ref(&boot))?
        } else {
            let mut paths = Vec::new();
            for a in dependencies {
                a.verify()?;
                paths.push(
                    a.path
                        .to_str()
                        .ok_or_else(|| JarError::Invalid("dependency path".into()))?,
                );
            }
            dex_loader(env, &paths.join(":"), &optimized, &boot)?
        };
        let bytes = checked(env, |e| e.byte_array_from_slice(&jar_sdk::generate()))?;
        let buffer = checked(env, |e| {
            e.call_static_method(
                "java/nio/ByteBuffer",
                "wrap",
                "([B)Ljava/nio/ByteBuffer;",
                &[JValue::Object(bytes.as_ref())],
            )
        })?
        .l()?;
        let sdk = checked(env, |e| {
            e.new_object(
                "dalvik/system/InMemoryDexClassLoader",
                "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
                &[
                    JValue::Object(&buffer),
                    JValue::Object(dependency_loader.as_obj()),
                ],
            )
        })?;
        // Force base resolution now. Missing non-framework types (safeDns' okhttp
        // descriptor, for example) are reported, not deferred as fake success.
        let _ = load_class(env, &sdk, jar_sdk::SPIDER)?;
        Ok(Self {
            context,
            sdk: checked(env, |e| e.new_global_ref(&sdk))?,
            boot: checked(env, |e| e.new_global_ref(&boot))?,
            _buffer: checked(env, |e| e.new_global_ref(&buffer))?,
            optimized,
            modules: HashMap::new(),
            instances: HashMap::new(),
        })
    }
    fn module(&mut self, env: &mut JNIEnv<'_>, source: &JarSource) -> Result<(), JarError> {
        let digest = &source.0.artifact.digest;
        if self.modules.contains_key(digest) {
            return Ok(());
        }
        if self.modules.len() >= MAX_JAR_SOURCES {
            return Err(JarError::TooManySources);
        }
        source.0.artifact.verify()?;
        let optimized = artifact_optimized_directory(&self.optimized, digest)?;
        let loader = dex_loader(
            env,
            source
                .0
                .artifact
                .path
                .to_str()
                .ok_or_else(|| JarError::Invalid("JAR path".into()))?,
            &optimized,
            self.sdk.as_obj(),
        )?;
        thread_context(env, loader.as_obj())?;
        let guard_library = optimized.join(if cfg!(target_pointer_width = "64") {
            "ftyguard_v8.so"
        } else {
            "ftyguard_v7.so"
        });
        let _ = ensure_guard_library(env, loader.as_obj(), &guard_library)?;
        // Init is optional, but if supplied its actual static init(Context) must
        // succeed before any source is published. No Java init Thread/join.
        let init = optional_class(env, loader.as_obj(), "com.github.catvod.spider.Init")?;
        log_loader_state(env, loader.as_obj(), init.as_ref());
        if let Some(init) = init {
            checked(env, |e| {
                e.call_static_method(
                    &init,
                    "init",
                    "(Landroid/content/Context;)V",
                    &[JValue::Object(self.context.as_obj())],
                )
            })?;
            #[cfg(target_os = "android")]
            {
                let context = checked(env, |e| {
                    e.call_static_method(&init, "context", "()Landroid/app/Application;", &[])
                })?
                .l()?;
                let loader_state = checked(env, |e| {
                    e.call_static_method(&init, "loader", "()Ldalvik/system/DexClassLoader;", &[])
                })?
                .l()?;
                log_android(&format!(
                    "Init.init context_null={} loader_null={}",
                    context.is_null(),
                    loader_state.is_null()
                ));
            }
        }
        self.modules.insert(digest.clone(), Module { loader });
        Ok(())
    }
    fn bind(&mut self, env: &mut JNIEnv<'_>, source: &JarSource) -> Result<bool, JarError> {
        if self.instances.contains_key(source.id()) {
            return Ok(false);
        }
        if self.instances.len() >= MAX_JAR_SOURCES {
            return Err(JarError::TooManySources);
        }
        self.module(env, source)?;
        let module = &self.modules[&source.0.artifact.digest];
        thread_context(env, module.loader.as_obj())?;
        let base = load_class(env, self.sdk.as_obj(), jar_sdk::SPIDER)?;
        // FanTaiHard guarded JARs resolve their real crawler through
        // Init.getSpider. Resolve it before constructing the guard so the
        // obfuscated constructor cannot retain a null delegate when the native
        // resolver expects a short class name.
        let mut object = JObject::null();
        if let Some(init) =
            optional_class(env, module.loader.as_obj(), "com.github.catvod.spider.Init")?
        {
            let full = source.0.class.clone();
            let short = full.rsplit('.').next().unwrap_or(full.as_str());
            let bare = short.strip_suffix("Guard").unwrap_or(short);
            let candidates = [full.as_str(), short, bare];
            for candidate in candidates {
                let name = checked(env, |e| e.new_string(candidate))?;
                let resolved = match env.call_static_method(
                    &init,
                    "getSpider",
                    "(Ljava/lang/String;)Lcom/github/catvod/crawler/Spider;",
                    &[JValue::Object(name.as_ref())],
                ) {
                    Ok(value) => value.l()?,
                    Err(error) => {
                        // A native resolver can reject an alias with a Java
                        // exception. Clear it and try the next canonical name
                        // before falling back to the guard constructor.
                        if env.exception_check().unwrap_or(false) {
                            let _ = env.exception_clear();
                        }
                        log_android(&format!("Init.getSpider({candidate}) failed: {error}"));
                        continue;
                    }
                };
                if !resolved.is_null() && checked(env, |e| e.is_instance_of(&resolved, &base))? {
                    object = resolved;
                    break;
                }
            }
        }
        if object.is_null() {
            let class = load_class(env, module.loader.as_obj(), &source.0.class)?;
            object = checked(env, |e| e.new_object(&class, "()V", &[]))?;
        }
        if !checked(env, |e| e.is_instance_of(&object, &base))? {
            return Err(JarError::Invalid("crawler is not a Spider".into()));
        }
        let ext = checked(env, |e| e.new_string(&source.0.ext_text))?;
        let initialized = checked(env, |e| {
            e.call_method(
                &object,
                "init",
                "(Landroid/content/Context;Ljava/lang/String;)V",
                &[
                    JValue::Object(self.context.as_obj()),
                    JValue::Object(ext.as_ref()),
                ],
            )
        });
        if let Err(error) = initialized {
            let _ = checked(env, |e| e.call_method(&object, "cancelByTag", "()V", &[]));
            let _ = checked(env, |e| e.call_method(&object, "destroy", "()V", &[]));
            return Err(error);
        }
        let object = checked(env, |e| e.new_global_ref(&object))?;
        self.instances.insert(
            source.id().into(),
            Instance {
                object,
                module: source.0.artifact.digest.clone(),
            },
        );
        Ok(true)
    }
    fn execute(
        &mut self,
        env: &mut JNIEnv<'_>,
        source: &JarSource,
        call: &JarCall,
    ) -> Result<JarOutput, JarError> {
        if matches!(call, JarCall::Cancel | JarCall::Destroy) {
            if let Some(instance) = self.instances.get(source.id()) {
                let context = thread_context(env, self.modules[&instance.module].loader.as_obj());
                let method = if matches!(call, JarCall::Cancel) {
                    "cancelByTag"
                } else {
                    "destroy"
                };
                let result = checked(env, |e| {
                    e.call_method(instance.object.as_obj(), method, "()V", &[])
                })
                .and_then(|_| context.map(|_| JarOutput::Unit));
                if matches!(call, JarCall::Destroy) {
                    let module = instance.module.clone();
                    self.instances.remove(source.id());
                    if !self.instances.values().any(|i| i.module == module) {
                        self.modules.remove(&module);
                    }
                }
                return result;
            }
            return Ok(JarOutput::Unit); // Nothing exists to cancel/destroy.
        }
        let fresh = self.bind(env, source)?;
        let instance = &self.instances[source.id()];
        let object = instance.object.as_obj();
        thread_context(env, self.modules[&instance.module].loader.as_obj())?;
        match call {
            JarCall::Init => {
                if !fresh {
                    let ext = checked(env, |e| e.new_string(&source.0.ext_text))?;
                    checked(env, |e| {
                        e.call_method(
                            object,
                            "init",
                            "(Landroid/content/Context;Ljava/lang/String;)V",
                            &[
                                JValue::Object(self.context.as_obj()),
                                JValue::Object(ext.as_ref()),
                            ],
                        )
                    })?;
                }
                Ok(JarOutput::Unit)
            }
            JarCall::Home { filter } => {
                require_override(env, object, "homeContent", &["boolean"])?;
                let v = checked(env, |e| {
                    e.call_method(
                        object,
                        "homeContent",
                        "(Z)Ljava/lang/String;",
                        &[JValue::Bool(u8::from(*filter))],
                    )
                })?
                .l()?;
                json_output(env, v)
            }
            JarCall::HomeVideo => {
                require_override(env, object, "homeVideoContent", &[])?;
                let v = checked(env, |e| {
                    e.call_method(object, "homeVideoContent", "()Ljava/lang/String;", &[])
                })?
                .l()?;
                json_output(env, v)
            }
            JarCall::Category {
                tid,
                page,
                filter,
                ext,
            } => {
                require_override(
                    env,
                    object,
                    "categoryContent",
                    &[
                        "java.lang.String",
                        "java.lang.String",
                        "boolean",
                        "java.util.HashMap",
                    ],
                )?;
                let tid = checked(env, |e| e.new_string(tid))?;
                let page = checked(env, |e| e.new_string(page))?;
                let pairs = ext
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), ext_value(v)?)))
                    .collect::<Result<Vec<_>, JarError>>()?;
                let map = java_map(env, pairs)?;
                let v = checked(env, |e| e.call_method(object, "categoryContent", "(Ljava/lang/String;Ljava/lang/String;ZLjava/util/HashMap;)Ljava/lang/String;", &[JValue::Object(tid.as_ref()), JValue::Object(page.as_ref()), JValue::Bool(u8::from(*filter)), JValue::Object(&map)]))?.l()?;
                json_output(env, v)
            }
            JarCall::Detail { ids } => {
                require_override(env, object, "detailContent", &["java.util.List"])?;
                let ids = java_list(env, ids)?;
                let v = checked(env, |e| {
                    e.call_method(
                        object,
                        "detailContent",
                        "(Ljava/util/List;)Ljava/lang/String;",
                        &[JValue::Object(&ids)],
                    )
                })?
                .l()?;
                json_output(env, v)
            }
            JarCall::Search {
                keyword,
                quick,
                page,
            } => {
                let key = checked(env, |e| e.new_string(keyword))?;
                let v = if let Some(page) = page {
                    require_override(
                        env,
                        object,
                        "searchContent",
                        &["java.lang.String", "boolean", "java.lang.String"],
                    )?;
                    let page = checked(env, |e| e.new_string(page))?;
                    checked(env, |e| {
                        e.call_method(
                            object,
                            "searchContent",
                            "(Ljava/lang/String;ZLjava/lang/String;)Ljava/lang/String;",
                            &[
                                JValue::Object(key.as_ref()),
                                JValue::Bool(u8::from(*quick)),
                                JValue::Object(page.as_ref()),
                            ],
                        )
                    })?
                    .l()?
                } else {
                    require_override(
                        env,
                        object,
                        "searchContent",
                        &["java.lang.String", "boolean"],
                    )?;
                    checked(env, |e| {
                        e.call_method(
                            object,
                            "searchContent",
                            "(Ljava/lang/String;Z)Ljava/lang/String;",
                            &[JValue::Object(key.as_ref()), JValue::Bool(u8::from(*quick))],
                        )
                    })?
                    .l()?
                };
                json_output(env, v)
            }
            JarCall::Player {
                flag,
                id,
                vip_flags,
            } => {
                require_override(
                    env,
                    object,
                    "playerContent",
                    &["java.lang.String", "java.lang.String", "java.util.List"],
                )?;
                let flag = checked(env, |e| e.new_string(flag))?;
                let id = checked(env, |e| e.new_string(id))?;
                let flags = java_list(env, vip_flags)?;
                let v = checked(env, |e| {
                    e.call_method(
                        object,
                        "playerContent",
                        "(Ljava/lang/String;Ljava/lang/String;Ljava/util/List;)Ljava/lang/String;",
                        &[
                            JValue::Object(flag.as_ref()),
                            JValue::Object(id.as_ref()),
                            JValue::Object(&flags),
                        ],
                    )
                })?
                .l()?;
                json_output(env, v)
            }
            JarCall::Live { url } => {
                require_override(env, object, "liveContent", &["java.lang.String"])?;
                let url = checked(env, |e| e.new_string(url))?;
                let v = checked(env, |e| {
                    e.call_method(
                        object,
                        "liveContent",
                        "(Ljava/lang/String;)Ljava/lang/String;",
                        &[JValue::Object(url.as_ref())],
                    )
                })?
                .l()?;
                let text = java_string(env, v, MAX_JAR_JSON_BYTES)?;
                if text.is_empty() {
                    return Err(JarError::Invalid("empty liveContent result".into()));
                }
                let json = serde_json::from_str(&text).ok();
                Ok(JarOutput::Live { text, json })
            }
            JarCall::IsVideo { url } => {
                require_override(env, object, "isVideoFormat", &["java.lang.String"])?;
                let url = checked(env, |e| e.new_string(url))?;
                Ok(JarOutput::Bool(
                    checked(env, |e| {
                        e.call_method(
                            object,
                            "isVideoFormat",
                            "(Ljava/lang/String;)Z",
                            &[JValue::Object(url.as_ref())],
                        )
                    })?
                    .z()?,
                ))
            }
            JarCall::ManualCheck => {
                require_override(env, object, "manualVideoCheck", &[])?;
                Ok(JarOutput::Bool(
                    checked(env, |e| {
                        e.call_method(object, "manualVideoCheck", "()Z", &[])
                    })?
                    .z()?,
                ))
            }
            JarCall::Proxy { params } => {
                let map = java_map(env, params.iter().map(|(k, v)| (k.clone(), v.clone())))?;
                let class = checked(env, |e| {
                    e.call_method(object, "getClass", "()Ljava/lang/Class;", &[])
                })?
                .l()?;
                let owner = method_owner(env, &class, "proxyLocal", &["java.util.Map"])?;
                let result = if owner.is_some_and(|name| name != jar_sdk::SPIDER) {
                    checked(env, |e| {
                        e.call_method(
                            object,
                            "proxyLocal",
                            "(Ljava/util/Map;)[Ljava/lang/Object;",
                            &[JValue::Object(&map)],
                        )
                    })?
                    .l()?
                } else {
                    let loader = &self.modules[&instance.module].loader;
                    let proxy =
                        optional_class(env, loader.as_obj(), "com.github.catvod.spider.Proxy")?
                            .ok_or_else(|| {
                                JarError::MissingCapability(
                                    "proxyLocal / static Proxy.proxy".into(),
                                )
                            })?;
                    checked(env, |e| {
                        e.call_static_method(
                            &proxy,
                            "proxy",
                            "(Ljava/util/Map;)[Ljava/lang/Object;",
                            &[JValue::Object(&map)],
                        )
                    })?
                    .l()?
                };
                proxy_output(env, result).map(JarOutput::Proxy)
            }
            JarCall::Cancel | JarCall::Destroy => {
                return Err(JarError::Invalid(
                    "lifecycle call reached spider dispatcher".into(),
                ))
            }
        }
    }
    fn destroy_all(&mut self, env: &mut JNIEnv<'_>) {
        for (_, instance) in self.instances.drain() {
            let _ = env.with_local_frame(32, |e| -> Result<(), JarError> {
                let _ = thread_context(e, self.modules[&instance.module].loader.as_obj());
                let _ = checked(e, |e| {
                    e.call_method(instance.object.as_obj(), "cancelByTag", "()V", &[])
                });
                let _ = checked(e, |e| {
                    e.call_method(instance.object.as_obj(), "destroy", "()V", &[])
                });
                Ok(())
            });
        }
        self.modules.clear();
        let _ = env.with_local_frame(16, |e| thread_context(e, self.boot.as_obj()));
    }
}
fn json_output(env: &mut JNIEnv<'_>, object: JObject<'_>) -> Result<JarOutput, JarError> {
    let text = java_string(env, object, MAX_JAR_JSON_BYTES)?;
    serde_json::from_str(&text)
        .map(JarOutput::Json)
        .map_err(|e| JarError::Json(e.to_string()))
}

fn proxy_body(env: &mut JNIEnv<'_>, body: &JObject<'_>) -> Result<Vec<u8>, JarError> {
    if body.is_null() {
        return Err(JarError::Invalid("null proxy body".into()));
    }
    if checked(env, |e| e.is_instance_of(body, "[B"))? {
        let array = JByteArray::from(checked(env, |e| e.new_local_ref(body))?);
        if checked(env, |e| e.get_array_length(&array))? as usize > MAX_JAR_PROXY_BYTES {
            return Err(JarError::Invalid("proxy body exceeds limit".into()));
        }
        return checked(env, |e| e.convert_byte_array(&array));
    }
    if checked(env, |e| e.is_instance_of(body, "java/lang/String"))? {
        let value = checked(env, |e| e.new_local_ref(body))?;
        return Ok(java_string(env, value, MAX_JAR_PROXY_BYTES)?.into_bytes());
    }
    if !checked(env, |e| e.is_instance_of(body, "java/io/InputStream"))? {
        return Err(JarError::Invalid(
            "unsupported proxy body (expected InputStream, byte[] or String)".into(),
        ));
    }
    let array = checked(env, |e| e.new_byte_array(16384))?;
    let mut bytes = Vec::new();
    let mut empty_reads = 0;
    let mut buffer = [0i8; 16384];
    loop {
        let count = checked(env, |e| {
            e.call_method(
                body,
                "read",
                "([BII)I",
                &[
                    JValue::Object(array.as_ref()),
                    JValue::Int(0),
                    JValue::Int(16384),
                ],
            )
        })?
        .i()?;
        if count == -1 {
            break;
        }
        if !(0..=16384).contains(&count) {
            return Err(JarError::Invalid("invalid InputStream read count".into()));
        }
        if count == 0 {
            empty_reads += 1;
            if empty_reads > 16 {
                return Err(JarError::Invalid(
                    "non-progressing proxy InputStream".into(),
                ));
            }
            continue;
        }
        empty_reads = 0;
        let count = count as usize;
        if bytes.len() + count > MAX_JAR_PROXY_BYTES {
            return Err(JarError::Invalid("proxy body exceeds limit".into()));
        }
        checked(env, |e| {
            e.get_byte_array_region(&array, 0, &mut buffer[..count])
        })?;
        bytes.extend(buffer[..count].iter().map(|b| *b as u8));
    }
    Ok(bytes)
}
fn proxy_headers(
    env: &mut JNIEnv<'_>,
    map: &JObject<'_>,
) -> Result<BTreeMap<String, String>, JarError> {
    let mut headers = BTreeMap::new();
    if map.is_null() {
        return Ok(headers);
    }
    if !checked(env, |e| e.is_instance_of(map, "java/util/Map"))? {
        return Err(JarError::Invalid("proxy headers must be a Map".into()));
    }
    let size = checked(env, |e| e.call_method(map, "size", "()I", &[]))?.i()?;
    if !(0..=128).contains(&size) {
        return Err(JarError::Invalid("proxy header count".into()));
    }
    let entries = checked(env, |e| {
        e.call_method(map, "entrySet", "()Ljava/util/Set;", &[])
    })?
    .l()?;
    let iterator = checked(env, |e| {
        e.call_method(&entries, "iterator", "()Ljava/util/Iterator;", &[])
    })?
    .l()?;
    let mut total = 0;
    for _ in 0..128 {
        if !checked(env, |e| e.call_method(&iterator, "hasNext", "()Z", &[]))?.z()? {
            return Ok(headers);
        }
        let pair = env.with_local_frame(16, |e| -> Result<(String, String), JarError> {
            let entry = checked(e, |e| {
                e.call_method(&iterator, "next", "()Ljava/lang/Object;", &[])
            })?
            .l()?;
            let key = checked(e, |e| {
                e.call_method(&entry, "getKey", "()Ljava/lang/Object;", &[])
            })?
            .l()?;
            let value = checked(e, |e| {
                e.call_method(&entry, "getValue", "()Ljava/lang/Object;", &[])
            })?
            .l()?;
            Ok((java_string(e, key, 8192)?, java_string(e, value, 8192)?))
        })?;
        total += pair.0.len() + pair.1.len();
        if total > 65536 {
            return Err(JarError::Invalid("proxy headers exceed limit".into()));
        }
        headers.insert(pair.0, pair.1);
    }
    if checked(env, |e| e.call_method(&iterator, "hasNext", "()Z", &[]))?.z()? {
        return Err(JarError::Invalid(
            "proxy header iterator exceeds limit".into(),
        ));
    }
    Ok(headers)
}
fn proxy_output(env: &mut JNIEnv<'_>, value: JObject<'_>) -> Result<JarProxy, JarError> {
    if value.is_null() {
        return Err(JarError::Invalid("null proxy result".into()));
    }
    if !checked(env, |e| e.is_instance_of(&value, "[Ljava/lang/Object;"))? {
        return Err(JarError::Invalid("proxy must return Object[]".into()));
    }
    let array = JObjectArray::from(value);
    let size = checked(env, |e| e.get_array_length(&array))?;
    if size < 3 {
        return Err(JarError::Invalid(
            "proxy must return [status,mime,body,headers?]".into(),
        ));
    }
    let body = checked(env, |e| e.get_object_array_element(&array, 2))?;
    let stream =
        !body.is_null() && checked(env, |e| e.is_instance_of(&body, "java/io/InputStream"))?;
    let result = (|| {
        // Even malformed overlong DTOs must close their supplied body stream.
        if size > 4 {
            return Err(JarError::Invalid(
                "proxy has unsupported extra fields".into(),
            ));
        }
        let status = checked(env, |e| e.get_object_array_element(&array, 0))?;
        if status.is_null() {
            return Err(JarError::Invalid("null proxy status".into()));
        }
        let status = if checked(env, |e| e.is_instance_of(&status, "java/lang/Number"))? {
            checked(env, |e| e.call_method(&status, "intValue", "()I", &[]))?.i()?
        } else {
            java_string(env, status, 3)?
                .parse::<i32>()
                .map_err(|_| JarError::Invalid("proxy status".into()))?
        };
        if !(100..=599).contains(&status) {
            return Err(JarError::Invalid("proxy HTTP status".into()));
        }
        let mime = checked(env, |e| e.get_object_array_element(&array, 1))?;
        let mime = java_string(env, mime, 8192)?;
        let headers = if size == 4 {
            let map = checked(env, |e| e.get_object_array_element(&array, 3))?;
            proxy_headers(env, &map)?
        } else {
            BTreeMap::new()
        };
        Ok(JarProxy {
            status: status as u16,
            mime,
            headers,
            body: proxy_body(env, &body)?,
        })
    })();
    if stream {
        let closed = checked(env, |e| e.call_method(&body, "close", "()V", &[]));
        if result.is_ok() {
            closed?;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn artifact(digest: &str) -> JarArtifact {
        JarArtifact {
            path: PathBuf::from("/private/module.jar"),
            digest: digest.into(),
            reference: JarReference::parse("https://example.invalid/module.jar").unwrap(),
        }
    }
    fn source(namespace: &str, ext: Option<Value>, digest: &str) -> JarSource {
        JarSource::new(namespace, "one", "csp_Test", ext, "", artifact(digest)).unwrap()
    }
    fn budget() -> Arc<Budget> {
        Arc::new(Budget {
            pending: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            owners: AtomicUsize::new(0),
        })
    }
    #[test]
    fn identity_preserves_full_binding_and_structured_ext() {
        let ext: Value = serde_json::from_str(
            r#"{"token":"unchanged","nested":{"n":900719925474099312345},"list":[1,true]}"#,
        )
        .unwrap();
        let a = source("subscription-a", Some(ext.clone()), "a");
        let b = source("subscription-a", Some(ext.clone()), "a");
        assert_eq!(a.id(), b.id());
        assert_eq!(a.ext(), Some(&ext));
        assert_eq!(a.key(), "one");
        assert_eq!(a.api(), "csp_Test");
        assert_eq!(a.jar(), "");
        assert_ne!(a.id(), source("subscription-b", Some(ext), "a").id());
        assert_ne!(a.id(), source("subscription-a", a.ext().cloned(), "b").id());
        assert_ne!(
            source("s", Some(serde_json::json!({})), "a").id(),
            source("s", Some(Value::String("{}".into())), "a").id()
        );
        assert!(a.0.ext_text.contains("900719925474099312345"));
    }
    #[test]
    fn suffix_is_strict_and_case_insensitive() {
        assert_eq!(
            JarReference::parse("https://example.invalid/a;md5; D41D8CD98F00B204E9800998ECF8427E ")
                .unwrap()
                .expected_md5
                .as_deref(),
            Some("d41d8cd98f00b204e9800998ecf8427e")
        );
        assert!(JarReference::parse("a;md5;bad").is_err());
        assert!(JarReference::parse("a;md5;x;md5;y").is_err());
        assert!(JarReference::parse("").is_err());
        assert!(JarReference::parse("a\n").is_err());
    }
    #[test]
    fn verifier_errors_are_redacted_and_dex_paths_are_digest_scoped() {
        assert_eq!(
            sanitize_java_error("java.lang.VerifyError: /data/user/0/app/rust-dex-cache/a.dex"),
            "JAR 字节码校验失败"
        );
        assert_eq!(
            sanitize_java_error("NoClassDefFoundError: /private/module.jar"),
            "JAR 依赖类缺失"
        );
        let root = std::env::temp_dir().join(format!(
            "tvbox-jar-optimized-{}",
            STAGING_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let a = artifact_optimized_directory(&root, "0123456789abcdef0123456789abcdef").unwrap();
        let b = artifact_optimized_directory(&root, "fedcba9876543210fedcba9876543210").unwrap();
        assert_ne!(a, b);
        assert!(a.ends_with("0123456789abcdef0123456789abcdef"));
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn category_values_do_not_destroy_nested_json() {
        assert_eq!(
            ext_value(&serde_json::json!({"x":[1,true]})).unwrap(),
            r#"{"x":[1,true]}"#
        );
        assert_eq!(ext_value(&Value::String("raw".into())).unwrap(), "raw");
        assert!(JarCall::Detail {
            ids: vec![String::new(); MAX_ITEMS + 1]
        }
        .bytes()
        .is_err());
        assert!(JarCall::Live {
            url: "x".repeat(MAX_JAR_JSON_BYTES + 1)
        }
        .bytes()
        .is_err());
    }
    #[test]
    fn bounded_admission_and_all_result_fences() {
        let budget = budget();
        assert!(reserve(&budget.pending, 1, 1));
        assert!(!reserve(&budget.pending, 1, 1));
        let permit = Permit {
            budget: budget.clone(),
            bytes: 0,
        };
        drop(permit);
        assert_eq!(budget.pending.load(Ordering::Acquire), 0);
        let (sender, receiver) = mpsc::sync_channel(1);
        let epoch = Arc::new(AtomicU64::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let ticket = JarTicket {
            receiver,
            cancelled: cancelled.clone(),
            budget: budget.clone(),
            generation: 0,
            source_epoch: epoch.clone(),
            epoch: 0,
        };
        sender.send(Ok(JarOutput::Bool(true))).unwrap();
        epoch.store(1, Ordering::Release);
        assert_eq!(ticket.recv(), Err(JarError::Cancelled));
        epoch.store(0, Ordering::Release);
        budget.generation.store(1, Ordering::Release);
        assert_eq!(ticket.fence(Ok(JarOutput::Unit)), Err(JarError::Cancelled));
        budget.generation.store(0, Ordering::Release);
        cancelled.store(true, Ordering::Release);
        assert_eq!(ticket.fence(Ok(JarOutput::Unit)), Err(JarError::Cancelled));
        cancelled.store(false, Ordering::Release);
        budget.stopped.store(true, Ordering::Release);
        assert_eq!(ticket.fence(Ok(JarOutput::Unit)), Err(JarError::Cancelled));
    }
    #[test]
    fn shard_is_stable_and_owner_queue_orders_source() {
        let source = source("subscription", None, "a");
        let budget = budget();
        let (tx, rx) = mpsc::sync_channel(3);
        let mut pool = JarPool {
            senders: vec![tx],
            workers: vec![],
            budget,
            epochs: Mutex::new(HashMap::new()),
            admission: Mutex::new(()),
        };
        let first = pool.submit(source.clone(), 0, JarCall::Init).unwrap();
        let second = pool.submit(source.clone(), 0, JarCall::HomeVideo).unwrap();
        assert!(matches!(rx.recv().unwrap().call, JarCall::Init));
        assert!(matches!(rx.recv().unwrap().call, JarCall::HomeVideo));
        let stale = pool
            .submit(source.clone(), 0, JarCall::ManualCheck)
            .unwrap();
        let cancellation = pool.cancel_source(source.clone()).unwrap();
        let job = rx.recv().unwrap();
        assert!(job.stale());
        drop(job);
        let job = rx.recv().unwrap();
        assert!(matches!(job.call, JarCall::Cancel));
        assert!(!job.stale());
        drop(cancellation);
        assert!(job.stale());
        assert!(job.must_execute()); // Lifecycle side effect survives discarded ticket.
        drop(job);
        let destroy = pool.submit(source, 0, JarCall::Destroy).unwrap();
        drop(destroy);
        let job = rx.recv().unwrap();
        assert!(job.stale());
        assert!(job.must_execute());
        drop((first, second, stale, job));
        pool.close();
    }
    #[test]
    fn atomic_md5_cache_publication_and_failed_stage_cleanup() {
        // No default OS temp/repository writes. The test runner explicitly selects
        // its approved private build scratch; absent that, this disk test skips.
        let Some(root) = std::env::var_os("TVBOX_JAR_TEST_DIR") else {
            return;
        };
        let dir = PathBuf::from(root).join(format!(
            "cache-test-{}-{}",
            std::process::id(),
            STAGING_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let cache = JarCache::new(&dir).unwrap();
        let bytes = b"external dex module test input";
        let digest = format!("{:x}", Md5::digest(bytes));
        let reference = format!("https://example.invalid/module.jar;md5;{digest}");
        let a = cache.publish(&reference, &bytes[..]).unwrap();
        assert_eq!(a.md5(), digest);
        a.verify().unwrap();
        let b = cache.publish(&reference, &bytes[..]).unwrap();
        assert_eq!(a.path(), b.path());
        assert!(cache
            .publish(
                "https://example.invalid/module.jar;md5;00000000000000000000000000000000",
                &bytes[..]
            )
            .is_err());
        assert!(cache
            .publish("https://example.invalid/module.jar", &b""[..])
            .is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        cache.lookup(&reference, &digest).unwrap();
        #[cfg(windows)]
        {
            let mut p = fs::metadata(a.path()).unwrap().permissions();
            p.set_readonly(false);
            fs::set_permissions(a.path(), p).unwrap();
        }
        fs::remove_file(a.path()).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}

fn run_owner(
    vm: Arc<JavaVM>,
    context: GlobalRef,
    optimized: PathBuf,
    dependencies: Vec<JarArtifact>,
    receiver: Receiver<Job>,
) {
    let mut env = match vm.attach_current_thread() {
        Ok(env) => env,
        Err(error) => {
            for job in receiver {
                let _ = job
                    .reply
                    .try_send(Err(JarError::Java(sanitize_java_error(&error.to_string()))));
            }
            return;
        }
    };
    let owner = env.with_local_frame(MAX_REFS as i32, |e| {
        Owner::new(e, context, optimized, &dependencies)
    });
    match owner {
        Err(error) => {
            for job in receiver {
                let result = if job.stale() {
                    JarError::Cancelled
                } else {
                    error.clone()
                };
                let _ = job.reply.try_send(Err(result));
            }
        }
        Ok(mut owner) => {
            for job in receiver {
                let result = if !job.must_execute() {
                    Err(JarError::Cancelled)
                } else {
                    env.with_local_frame(MAX_REFS as i32, |e| {
                        owner.execute(e, &job.source, &job.call)
                    })
                };
                let reset = env.with_local_frame(16, |e| thread_context(e, owner.sdk.as_obj()));
                let result = result.and_then(|output| reset.map(|_| output));
                let result = if job.stale() {
                    Err(JarError::Cancelled)
                } else {
                    result
                };
                let _ = job.reply.try_send(result);
            }
            owner.destroy_all(&mut env);
            drop(owner); // All GlobalRefs released before AttachGuard detaches.
        }
    }
}
