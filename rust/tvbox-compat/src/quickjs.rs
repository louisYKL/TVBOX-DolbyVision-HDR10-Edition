//! QuickJS crawler execution, entirely on bounded Rust owner threads.
//!
//! A worker owns one 16 MiB Runtime and at most four independent source Contexts.
//! Source affinity and a FIFO command queue preserve `init`/crawler state; different
//! workers execute concurrently. No QuickJS value or context crosses a thread.
//! Entry modules are explicit UTF-8 source. Dependencies come from the supplied
//! map or [`QuickJsHost::module_source`] for canonical HTTP(S) URLs, with per-source
//! count/text limits. Legacy QuickJS bytecode is never interpreted as new bytecode.
//!
//! Host adapters are synchronous and MUST respect [`QuickJsHostContext::check`]
//! and its deadline, including during network I/O. QuickJS interrupts cannot
//! preempt arbitrary blocking Rust host code. Native timers execute asynchronously
//! only in the current invocation's owner-thread job/Promise pump, never on a
//! timer thread. Future timers are discarded when that invocation completes;
//! callbacks do not outlive its cancellation/generation scope. Java/Dex `jsapi`
//! and WeakRef/FinalizationRegistry are not emulated. An interrupted/failed call
//! discards the owner runtime; sibling sources must explicitly load/init again.

use crate::CancellationToken;
use rquickjs::function::Args;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{
    qjs, Context, Ctx, Exception, Function, Module, Object, Persistent, Runtime, Value,
};
use serde_json::{json, Value as JsonValue};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use url::Url;

pub const QUICKJS_MEMORY_LIMIT: usize = 16 * 1024 * 1024;
pub const QUICKJS_STACK_LIMIT: usize = 256 * 1024;
pub const QUICKJS_WORKER_STACK: usize = 2 * 1024 * 1024;
pub const QUICKJS_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_QUICKJS_WORKERS: usize = 3;
pub const MAX_QUICKJS_CONTEXTS_PER_WORKER: usize = 4;
pub const MAX_QUICKJS_JSON_BYTES: usize = 1024 * 1024;
pub const MAX_QUICKJS_MODULE_BYTES: usize = 1024 * 1024;
pub const MAX_QUICKJS_SOURCE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_QUICKJS_PENDING: usize = 32;
pub const MAX_QUICKJS_QUEUED_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_QUICKJS_JOBS: usize = 1024;
pub const MAX_QUICKJS_TIMERS: usize = 64;
pub const MAX_QUICKJS_TIMER_ARGS: usize = 64;
const MAX_NAME_BYTES: usize = 4096;
const MAX_DEPENDENCIES: usize = 32;
const MAX_ERROR_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickJsError {
    NoWorkers,
    Busy,
    Shutdown,
    Cancelled,
    Timeout,
    NotLoaded(String),
    InvalidInput(String),
    TooLarge { size: usize, limit: usize },
    Unsupported(String),
    MissingMethod(String),
    PendingPromise,
    JobLimit,
    JavaScript(String),
    Worker(String),
}

impl fmt::Display for QuickJsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoWorkers => f.write_str(
                "QuickJS background pool requires two cores; use QuickJsForeground on one core",
            ),
            Self::Busy => f.write_str("QuickJS source or queue admission limit reached"),
            Self::Shutdown => f.write_str("QuickJS executor shut down"),
            Self::Cancelled => f.write_str("QuickJS call cancelled; owner runtime invalidated"),
            Self::Timeout => {
                f.write_str("QuickJS five-second deadline exceeded; owner runtime invalidated")
            }
            Self::NotLoaded(id) => write!(
                f,
                "QuickJS source not loaded (or runtime invalidated): {id}"
            ),
            Self::InvalidInput(s) => write!(f, "invalid QuickJS input: {s}"),
            Self::TooLarge { size, limit } => {
                write!(f, "QuickJS input/output size {size} exceeds {limit}")
            }
            Self::Unsupported(s) => write!(f, "unsupported QuickJS capability: {s}"),
            Self::MissingMethod(s) => write!(f, "crawler method is not a function: {s}"),
            Self::PendingPromise => {
                f.write_str("Promise cannot settle without an unsupported external event")
            }
            Self::JobLimit => f.write_str("QuickJS Promise job limit exceeded"),
            Self::JavaScript(s) => write!(f, "QuickJS exception: {s}"),
            Self::Worker(s) => write!(f, "QuickJS worker failure: {s}"),
        }
    }
}
impl std::error::Error for QuickJsError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickJsHostError {
    Unsupported(String),
    Failed(String),
    Cancelled,
    Timeout,
}
impl fmt::Display for QuickJsHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(s) => write!(f, "unsupported host capability: {s}"),
            Self::Failed(s) => write!(f, "host failure: {s}"),
            Self::Cancelled => f.write_str("host call cancelled"),
            Self::Timeout => f.write_str("host deadline exceeded"),
        }
    }
}
impl std::error::Error for QuickJsHostError {}

/// Passed to every host adapter. The deadline includes queue wait and is never
/// longer than five seconds. Adapters must also bound their own response buffers.
#[derive(Clone)]
pub struct QuickJsHostContext {
    pub source_id: Arc<str>,
    pub deadline: Instant,
    pub cancellation: CancellationToken,
    shutdown: CancellationToken,
}
impl QuickJsHostContext {
    /// Compose another Rust engine's cancellation scope without creating watcher
    /// threads or exposing QuickJS values/context ownership.
    pub fn scoped(source_id: Arc<str>, deadline: Instant, cancellation: CancellationToken) -> Self {
        Self {
            source_id,
            deadline,
            cancellation,
            shutdown: CancellationToken::new(),
        }
    }
    pub fn check(&self) -> Result<(), QuickJsHostError> {
        if Instant::now() >= self.deadline {
            Err(QuickJsHostError::Timeout)
        } else if self.cancellation.is_cancelled() || self.shutdown.is_cancelled() {
            Err(QuickJsHostError::Cancelled)
        } else {
            Ok(())
        }
    }
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    fn check_js(&self) -> Result<(), QuickJsError> {
        self.check().map_err(|e| match e {
            QuickJsHostError::Timeout => QuickJsError::Timeout,
            _ => QuickJsError::Cancelled,
        })
    }
}

/// Native integration boundary, not a claim of Java host-API equivalence.
///
/// `req` receives the original structured options (`method`, `headers`, `data`,
/// `body`, `buffer`, `redirect`, `timeout`, etc.) and must return the real response
/// object, typically `{ok,status,url,headers,content}`. `crypto` and `parse` use
/// the exact Java Global method names and positional JSON arguments. `other`
/// handles `getProxy`, `js2Proxy`, `local.get/set/delete`, `s2t`, and `t2s`.
/// Defaults throw explicit, catchable JavaScript errors, not empty successes.
pub trait QuickJsHost: Send + Sync + 'static {
    /// Fetch a missing ES dependency by its canonical HTTP(S) URL. Never return
    /// bytecode or guessed local paths. The adapter MUST bound its response body
    /// to MAX_QUICKJS_MODULE_BYTES and honor cancellation/deadline during I/O.
    /// Explicitly supplied modules take precedence; fetched text is cached only
    /// in this source's namespace and counts toward its 32-dependency/2 MiB cap.
    fn module_source(
        &self,
        _context: &QuickJsHostContext,
        _canonical_url: &str,
    ) -> Result<String, QuickJsHostError> {
        Err(QuickJsHostError::Unsupported("module_source".into()))
    }
    fn req(
        &self,
        _context: &QuickJsHostContext,
        _url: &str,
        _options: &JsonValue,
    ) -> Result<JsonValue, QuickJsHostError> {
        Err(QuickJsHostError::Unsupported("req".into()))
    }
    fn crypto(
        &self,
        _context: &QuickJsHostContext,
        operation: &str,
        _args: &[JsonValue],
    ) -> Result<JsonValue, QuickJsHostError> {
        Err(QuickJsHostError::Unsupported(operation.into()))
    }
    fn parse(
        &self,
        _context: &QuickJsHostContext,
        operation: &str,
        _args: &[JsonValue],
    ) -> Result<JsonValue, QuickJsHostError> {
        Err(QuickJsHostError::Unsupported(operation.into()))
    }
    fn other(
        &self,
        _context: &QuickJsHostContext,
        operation: &str,
        _args: &[JsonValue],
    ) -> Result<JsonValue, QuickJsHostError> {
        Err(QuickJsHostError::Unsupported(operation.into()))
    }
    /// Logging is optional and is deliberately not treated as a crawler result.
    fn log(&self, _context: &QuickJsHostContext, _level: &str, _args: &[JsonValue]) {}
}

#[derive(Default)]
pub struct UnsupportedQuickJsHost;
impl QuickJsHost for UnsupportedQuickJsHost {}

/// Explicit entry selection; no regex rewriting of a subscription's JavaScript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickJsEntry {
    /// ES module's default object, or a default factory returning that object.
    Default,
    /// ES module's named `__jsEvalReturn()` export; init receives CatVod config.
    CatVodFactory,
    /// Plain script assigning `globalThis.__JS_SPIDER__` (imports unavailable).
    GlobalSpider,
}

#[derive(Clone, Debug)]
pub struct QuickJsSource {
    pub name: String,
    pub code: String,
    /// Canonical module names, e.g. `lib/helper.js` or absolute URLs. Resolution
    /// uses the importing module's name. Missing canonical HTTP(S) dependencies
    /// can be provided by QuickJsHost::module_source under the same quotas.
    pub dependencies: BTreeMap<String, String>,
    pub entry: QuickJsEntry,
    /// For CatVod, pass Java JsSpider's `J + MD5(source key)` if its exact key is
    /// required. This adapter preserves the supplied opaque key, not a new hash.
    pub spider_key: String,
}
impl QuickJsSource {
    pub fn es_module(name: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            code: code.into(),
            dependencies: BTreeMap::new(),
            entry: QuickJsEntry::Default,
            spider_key: String::new(),
        }
    }
    pub fn with_entry(mut self, entry: QuickJsEntry) -> Self {
        self.entry = entry;
        self
    }
    pub fn with_spider_key(mut self, key: impl Into<String>) -> Self {
        self.spider_key = key.into();
        self
    }
    fn validate(&self) -> Result<usize, QuickJsError> {
        validate_name(&self.name)?;
        if self.dependencies.len() > MAX_DEPENDENCIES {
            return Err(QuickJsError::Busy);
        }
        if self.entry == QuickJsEntry::CatVodFactory {
            validate_name(&self.spider_key)?;
        }
        check_size(self.spider_key.len(), MAX_NAME_BYTES)?;
        validate_code(&self.code)?;
        let mut bytes = self.name.len() + self.code.len() + self.spider_key.len();
        for (name, code) in &self.dependencies {
            validate_name(name)?;
            if name == &self.name {
                return Err(QuickJsError::InvalidInput(
                    "dependency duplicates entry module".into(),
                ));
            }
            validate_code(code)?;
            bytes = bytes.saturating_add(name.len()).saturating_add(code.len());
        }
        check_size(bytes, MAX_QUICKJS_SOURCE_BYTES)?;
        Ok(bytes)
    }
}

/// Shapes match JsSpider.java, including detail's first ID and string page.
#[derive(Clone, Debug, PartialEq)]
pub enum QuickJsMethod {
    Init {
        ext: JsonValue,
    },
    Home {
        filter: bool,
    },
    HomeVod,
    Category {
        tid: String,
        page: String,
        filter: bool,
        extend: JsonValue,
    },
    Detail {
        ids: Vec<String>,
    },
    Search {
        key: String,
        quick: bool,
    },
    Play {
        flag: String,
        id: String,
        vip_flags: Vec<String>,
    },
    Proxy {
        params: JsonValue,
    },
    Sniffer,
    IsVideo {
        url: String,
    },
}
impl QuickJsMethod {
    /// Java's init parses any valid JSON ext, otherwise passes the original text.
    pub fn init_ext(ext: &str) -> Result<Self, QuickJsError> {
        check_size(ext.len(), MAX_QUICKJS_JSON_BYTES)?;
        let ext = serde_json::from_str(ext).unwrap_or_else(|_| JsonValue::String(ext.into()));
        let method = Self::Init { ext };
        method.arguments(false, "")?;
        Ok(method)
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Init { .. } => "init",
            Self::Home { .. } => "home",
            Self::HomeVod => "homeVod",
            Self::Category { .. } => "category",
            Self::Detail { .. } => "detail",
            Self::Search { .. } => "search",
            Self::Play { .. } => "play",
            Self::Proxy { .. } => "proxy",
            Self::Sniffer => "sniffer",
            Self::IsVideo { .. } => "isVideo",
        }
    }
    fn retained_input_bytes(&self) -> Result<usize, QuickJsError> {
        let bytes = match self {
            Self::Init { ext } => bounded_json(ext)?.len(),
            Self::Category {
                tid, page, extend, ..
            } => tid
                .len()
                .saturating_add(page.len())
                .saturating_add(bounded_json(extend)?.len()),
            Self::Detail { ids } => bounded_json(ids)?.len(),
            Self::Search { key, .. } => key.len(),
            Self::Play {
                flag,
                id,
                vip_flags,
            } => flag
                .len()
                .saturating_add(id.len())
                .saturating_add(bounded_json(vip_flags)?.len()),
            Self::Proxy { params } => bounded_json(params)?.len(),
            Self::IsVideo { url } => url.len(),
            _ => 0,
        };
        check_size(bytes, MAX_QUICKJS_JSON_BYTES)?;
        Ok(bytes)
    }
    fn arguments(&self, catvod: bool, spider_key: &str) -> Result<String, QuickJsError> {
        // Bound the complete caller-supplied value BEFORE cloning/building args.
        match self {
            Self::Init { ext } => {
                bounded_json(ext)?;
            }
            Self::Category {
                tid, page, extend, ..
            } => {
                check_size(tid.len().saturating_add(page.len()), MAX_QUICKJS_JSON_BYTES)?;
                bounded_json(extend)?;
                if !extend.is_object() {
                    return Err(QuickJsError::InvalidInput(
                        "category extend must be an object".into(),
                    ));
                }
            }
            Self::Detail { ids } => {
                bounded_json(ids)?;
            }
            Self::Search { key, .. } => {
                check_size(key.len(), MAX_QUICKJS_JSON_BYTES)?;
            }
            Self::Play {
                flag,
                id,
                vip_flags,
            } => {
                check_size(flag.len().saturating_add(id.len()), MAX_QUICKJS_JSON_BYTES)?;
                bounded_json(vip_flags)?;
            }
            Self::Proxy { params } => {
                bounded_json(params)?;
            }
            Self::IsVideo { url } => {
                check_size(url.len(), MAX_QUICKJS_JSON_BYTES)?;
            }
            _ => {}
        }
        let args = match self {
            Self::Init { ext } if catvod => json!([{ "stype": 3, "skey": spider_key, "ext": ext }]),
            Self::Init { ext } => json!([ext]),
            Self::Home { filter } => json!([filter]),
            Self::HomeVod | Self::Sniffer => json!([]),
            Self::Category {
                tid,
                page,
                filter,
                extend,
            } => json!([tid, page, filter, extend]),
            Self::Detail { ids } => {
                json!([ids.first().ok_or_else(|| QuickJsError::InvalidInput(
                    "detail requires at least one ID".into()
                ))?])
            }
            Self::Search { key, quick } => json!([key, quick]),
            Self::Play {
                flag,
                id,
                vip_flags,
            } => json!([flag, id, vip_flags]),
            Self::IsVideo { url } => json!([url]),
            Self::Proxy { params } => {
                let params = params.as_object().ok_or_else(|| {
                    QuickJsError::InvalidInput("proxy params must be an object".into())
                })?;
                if params.get("from").and_then(JsonValue::as_str) == Some("catvod") {
                    let url = params
                        .get("url")
                        .and_then(JsonValue::as_str)
                        .ok_or_else(|| {
                            QuickJsError::InvalidInput("CatVod proxy requires url".into())
                        })?;
                    let header = params.get("header").ok_or_else(|| {
                        QuickJsError::InvalidInput("CatVod proxy requires header".into())
                    })?;
                    let header = match header {
                        JsonValue::String(s) => {
                            serde_json::from_str::<JsonValue>(s).map_err(|_| {
                                QuickJsError::InvalidInput("CatVod proxy header is not JSON".into())
                            })?
                        }
                        value => value.clone(),
                    };
                    let mut segments: Vec<_> = url.split('/').collect();
                    while segments.len() > 1 && segments.last() == Some(&"") {
                        segments.pop();
                    }
                    json!([segments, header])
                } else {
                    json!([params])
                }
            }
        };
        bounded_json(&args)
    }
}

/// Strings stay strings (including a crawler's JSON-text string), structured
/// results stay JSON, and init's undefined is distinct from JSON null.
#[derive(Clone, Debug, PartialEq)]
pub enum QuickJsOutput {
    Undefined,
    Json(JsonValue),
}
impl QuickJsOutput {
    pub fn into_text(self) -> Option<String> {
        match self {
            Self::Undefined => None,
            Self::Json(JsonValue::String(s)) => Some(s),
            Self::Json(value) => Some(value.to_string()),
        }
    }
}

type Control = Rc<RefCell<Option<QuickJsHostContext>>>;
type ModuleRegistry = Rc<RefCell<ModuleStore>>;
#[derive(Default)]
struct ModuleStore {
    code: HashMap<String, Arc<str>>,
    scopes: HashMap<String, SourceModules>,
}
struct SourceModules {
    source_id: Arc<str>,
    owner_context: usize,
    host: Arc<dyn QuickJsHost>,
    bytes: usize,
    count: usize,
}
fn active_budget(control: &Control) -> Result<QuickJsHostContext, QuickJsError> {
    let budget = control
        .borrow()
        .as_ref()
        .cloned()
        .ok_or_else(|| QuickJsError::Worker("missing call budget".into()))?;
    budget.check_js()?;
    Ok(budget)
}
fn module_owner<'a>(
    store: &'a ModuleStore,
    ctx: &Ctx<'_>,
    prefix: &str,
    budget: &QuickJsHostContext,
) -> Result<&'a SourceModules, QuickJsError> {
    let scope = store
        .scopes
        .get(prefix)
        .ok_or_else(|| QuickJsError::InvalidInput("retired or unknown module namespace".into()))?;
    if scope.source_id != budget.source_id || scope.owner_context != ctx.as_raw().as_ptr() as usize
    {
        return Err(QuickJsError::InvalidInput(
            "module belongs to a different source/context".into(),
        ));
    }
    Ok(scope)
}
fn fetchable_module(name: &str) -> Result<(), QuickJsError> {
    validate_name(name)?;
    let url = Url::parse(name).map_err(|_| {
        QuickJsError::Unsupported(
            "missing dependency needs an explicit map entry or canonical HTTP(S) module URL".into(),
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(QuickJsError::Unsupported(
            "module_source accepts only canonical HTTP(S) URLs".into(),
        ));
    }
    Ok(())
}
struct SourceResolver {
    modules: ModuleRegistry,
    control: Control,
}
impl Resolver for SourceResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let resolve = || -> Result<String, QuickJsError> {
            if attributes.is_some() {
                return Err(QuickJsError::Unsupported("import attributes".into()));
            }
            let (prefix, base) = base
                .split_once(':')
                .ok_or_else(|| QuickJsError::InvalidInput("missing source namespace".into()))?;
            let normalized = normalize_module(base, name)?;
            validate_name(&normalized)?;
            let key = format!("{prefix}:{normalized}");
            let budget = active_budget(&self.control)?;
            let store = self.modules.borrow();
            let scope = module_owner(&store, ctx, prefix, &budget)?;
            if !store.code.contains_key(&key) {
                fetchable_module(&normalized)?;
                if scope.count >= MAX_DEPENDENCIES + 1 || scope.bytes >= MAX_QUICKJS_SOURCE_BYTES {
                    return Err(QuickJsError::Busy);
                }
            }
            Ok(key)
        };
        resolve().map_err(|e| {
            rquickjs::Error::new_resolving_message(base, name, short_error(&e.to_string()))
        })
    }
}
struct SourceLoader {
    modules: ModuleRegistry,
    control: Control,
}
impl Loader for SourceLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = || -> Result<Arc<str>, QuickJsError> {
            if attributes.is_some() {
                return Err(QuickJsError::Unsupported("import attributes".into()));
            }
            let (prefix, canonical) = name
                .split_once(':')
                .ok_or_else(|| QuickJsError::InvalidInput("missing source namespace".into()))?;
            let budget = active_budget(&self.control)?;
            let host = {
                let store = self.modules.borrow();
                let scope = module_owner(&store, ctx, prefix, &budget)?;
                if let Some(code) = store.code.get(name) {
                    return Ok(Arc::clone(code));
                }
                fetchable_module(canonical)?;
                if scope.count >= MAX_DEPENDENCIES + 1 || scope.bytes >= MAX_QUICKJS_SOURCE_BYTES {
                    return Err(QuickJsError::Busy);
                }
                Arc::clone(&scope.host)
            };
            // No RefCell/runtime state borrow is held while adapter code runs.
            // Never unwind from a user adapter through the C module loader ABI.
            let code = catch_unwind(AssertUnwindSafe(|| host.module_source(&budget, canonical)))
                .map_err(|_| QuickJsError::Worker("module_source adapter panicked".into()))?;
            budget.check_js()?;
            let code = code.map_err(host_error)?;
            validate_code(&code)?;
            let mut store = self.modules.borrow_mut();
            let scope = store.scopes.get_mut(prefix).ok_or_else(|| {
                QuickJsError::InvalidInput("module namespace retired during fetch".into())
            })?;
            let bytes = scope
                .bytes
                .saturating_add(canonical.len())
                .saturating_add(code.len());
            check_size(bytes, MAX_QUICKJS_SOURCE_BYTES)?;
            if scope.count >= MAX_DEPENDENCIES + 1 {
                return Err(QuickJsError::Busy);
            }
            scope.bytes = bytes;
            scope.count += 1;
            let code: Arc<str> = Arc::from(code);
            store.code.insert(name.into(), Arc::clone(&code));
            Ok(code)
        };
        let code = source()
            .map_err(|e| rquickjs::Error::new_loading_message(name, short_error(&e.to_string())))?;
        Module::declare(ctx.clone(), name, code.as_bytes())
    }
}
fn normalize_module(base: &str, name: &str) -> Result<String, QuickJsError> {
    validate_name(name)?;
    if let Ok(url) = Url::parse(name) {
        return Ok(url.to_string());
    }
    if let Ok(base) = Url::parse(base) {
        return base
            .join(name)
            .map(|u| u.to_string())
            .map_err(|e| QuickJsError::InvalidInput(e.to_string()));
    }
    let root = Url::parse("tvbox://modules/")
        .map_err(|error| QuickJsError::InvalidInput(error.to_string()))?;
    let resolved = root
        .join(base)
        .and_then(|u| u.join(name))
        .map_err(|e| QuickJsError::InvalidInput(e.to_string()))?;
    let mut result = resolved.path().trim_start_matches('/').to_owned();
    if let Some(query) = resolved.query() {
        result.push('?');
        result.push_str(query);
    }
    if let Some(fragment) = resolved.fragment() {
        result.push('#');
        result.push_str(fragment);
    }
    validate_name(&result)?;
    Ok(result)
}

type Timers = Rc<RefCell<TimerQueue>>;
#[derive(Clone)]
struct TimerEntry {
    callback: Persistent<Function<'static>>,
    args: Vec<Persistent<Value<'static>>>,
    due: Instant,
    interval: Option<Duration>,
}
struct TimerQueue {
    source_id: Arc<str>,
    owner_context: usize,
    next_id: u32,
    active: bool,
    entries: BTreeMap<u32, TimerEntry>,
}
impl TimerQueue {
    fn new(source_id: &str, context: &Context) -> Self {
        Self {
            source_id: Arc::from(source_id),
            owner_context: context.as_raw().as_ptr() as usize,
            next_id: 0,
            active: false,
            entries: BTreeMap::new(),
        }
    }
    fn check_owner(&self, ctx: &Ctx<'_>, budget: &QuickJsHostContext) -> Result<(), QuickJsError> {
        budget.check_js()?;
        if !self.active
            || self.source_id != budget.source_id
            || self.owner_context != ctx.as_raw().as_ptr() as usize
        {
            return Err(QuickJsError::InvalidInput(
                "timer belongs to a retired/different source invocation".into(),
            ));
        }
        Ok(())
    }
    fn finish(&mut self) {
        self.entries.clear();
        self.active = false;
    }
}
/// An invocation cannot leave callback/context reference cycles or late timers.
struct TimerOperation {
    queue: Timers,
}
impl TimerOperation {
    fn begin(queue: &Timers, control: &Control) -> Result<Self, QuickJsError> {
        let budget = active_budget(control)?;
        let mut timers = queue.borrow_mut();
        if timers.source_id != budget.source_id {
            return Err(QuickJsError::InvalidInput("timer source mismatch".into()));
        }
        timers.finish();
        timers.active = true;
        Ok(Self {
            queue: Rc::clone(queue),
        })
    }
}
impl Drop for TimerOperation {
    fn drop(&mut self) {
        self.queue.borrow_mut().finish();
    }
}
fn step_timer(
    ctx: &Ctx<'_>,
    control: &Control,
    timers: &Timers,
    jobs: &mut usize,
) -> Result<bool, QuickJsError> {
    let budget = active_budget(control)?;
    let timer = {
        let mut queue = timers.borrow_mut();
        queue.check_owner(ctx, &budget)?;
        let now = Instant::now();
        let Some(id) = queue
            .entries
            .iter()
            .filter(|(_, entry)| entry.due <= now)
            .min_by_key(|(id, entry)| (entry.due, **id))
            .map(|(&id, _)| id)
        else {
            return Ok(false);
        };
        if *jobs >= MAX_QUICKJS_JOBS {
            return Err(QuickJsError::JobLimit);
        }
        let Some(timer) = queue.entries.remove(&id) else {
            // The queue is owner-thread confined, but keep a malformed or
            // reentrant timer state recoverable instead of panicking.
            return Err(QuickJsError::InvalidInput("timer entry disappeared".into()));
        };
        // Leave the interval registered during its callback so clearInterval(id)
        // works, including self-cancellation. No queue borrow survives JS calls.
        if let Some(interval) = timer.interval {
            let mut next = timer.clone();
            next.due = now + interval;
            queue.entries.insert(id, next);
        }
        timer
    };
    *jobs += 1;
    let callback = timer.callback.restore(ctx).map_err(|e| js_error(ctx, e))?;
    let mut args = Args::new(ctx.clone(), timer.args.len());
    args.this(ctx.globals()).map_err(|e| js_error(ctx, e))?;
    for value in timer.args {
        args.push_arg(value.restore(ctx).map_err(|e| js_error(ctx, e))?)
            .map_err(|e| js_error(ctx, e))?;
    }
    callback
        .call_arg::<Value>(args)
        .map_err(|e| js_error(ctx, e))?;
    budget.check_js()?;
    Ok(true)
}
fn wait_for_timer(ctx: &Ctx<'_>, control: &Control, timers: &Timers) -> Result<bool, QuickJsError> {
    let budget = active_budget(control)?;
    let due = {
        let queue = timers.borrow();
        queue.check_owner(ctx, &budget)?;
        queue.entries.values().map(|entry| entry.due).min()
    };
    let Some(due) = due else {
        return Ok(false);
    };
    let wait = due
        .saturating_duration_since(Instant::now())
        .min(budget.remaining())
        .min(Duration::from_millis(10));
    // Wake on cancellation; a separate shutdown token is checked at most 10 ms
    // later. There is no timer thread or callbacks outside this owner pump.
    budget.cancellation.wait_cancelled_timeout(wait);
    budget.check_js()?;
    Ok(true)
}

// Drop order matters: persistent spider values, then contexts, then runtime.
struct SourceContext {
    spider: Persistent<Object<'static>>,
    context: Context,
    timers: Timers,
    prefix: String,
    catvod: bool,
    spider_key: String,
}
impl Drop for SourceContext {
    fn drop(&mut self) {
        self.timers.borrow_mut().finish();
    }
}
struct WorkerRuntime {
    sources: HashMap<String, SourceContext>,
    modules: ModuleRegistry,
    control: Control,
    next_namespace: u64,
    runtime: Runtime,
}
impl WorkerRuntime {
    fn new() -> Result<Self, QuickJsError> {
        let runtime = Runtime::new().map_err(|e| QuickJsError::Worker(e.to_string()))?;
        // The system allocator is intentional: rust-alloc/custom allocators make
        // rquickjs's built-in set_memory_limit a no-op.
        runtime.set_memory_limit(QUICKJS_MEMORY_LIMIT);
        runtime.set_max_stack_size(QUICKJS_STACK_LIMIT);
        runtime.set_gc_threshold(QUICKJS_MEMORY_LIMIT / 2);
        let control: Control = Rc::new(RefCell::new(None));
        let interrupt = Rc::clone(&control);
        runtime.set_interrupt_handler(Some(Box::new(move || {
            interrupt
                .borrow()
                .as_ref()
                .is_some_and(|c| c.check().is_err())
        })));
        let modules: ModuleRegistry = Rc::new(RefCell::new(ModuleStore::default()));
        runtime.set_loader(
            SourceResolver {
                modules: Rc::clone(&modules),
                control: Rc::clone(&control),
            },
            SourceLoader {
                modules: Rc::clone(&modules),
                control: Rc::clone(&control),
            },
        );
        Ok(Self {
            sources: HashMap::new(),
            modules,
            control,
            next_namespace: 0,
            runtime,
        })
    }
    fn unload(&mut self, id: &str) {
        if let Some(source) = self.sources.remove(id) {
            let prefix = format!("{}:", source.prefix);
            {
                let mut modules = self.modules.borrow_mut();
                modules.code.retain(|name, _| !name.starts_with(&prefix));
                modules.scopes.remove(&source.prefix);
            }
            drop(source);
            self.runtime.run_gc();
        }
    }
    fn load(
        &mut self,
        id: &str,
        source: QuickJsSource,
        host: Arc<dyn QuickJsHost>,
    ) -> Result<QuickJsOutput, QuickJsError> {
        let source_bytes = source.validate()?;
        self.unload(id);
        if self.sources.len() >= MAX_QUICKJS_CONTEXTS_PER_WORKER {
            return Err(QuickJsError::Busy);
        }
        self.next_namespace = self
            .next_namespace
            .checked_add(1)
            .ok_or_else(|| QuickJsError::Worker("module namespace exhausted".into()))?;
        let prefix = format!("tvbox-{}", self.next_namespace);
        let entry_name = normalize_module("", &source.name)?;
        let module_name = format!("{prefix}:{entry_name}");
        // GC-triggered FinalizationRegistry callbacks can otherwise run under a
        // different source's host budget on a shared runtime. Do not install the
        // WeakRef/FinalizationRegistry intrinsic; those capabilities are absent.
        use rquickjs::context::intrinsic as js;
        let context = Context::custom::<(
            js::Date,
            js::Eval,
            js::RegExpCompiler,
            js::RegExp,
            js::Json,
            js::Proxy,
            js::MapSet,
            js::TypedArrays,
            js::Promise,
            js::Performance,
            js::DOMException,
        )>(&self.runtime)
        .map_err(|e| QuickJsError::Worker(e.to_string()))?;
        {
            let mut modules = self.modules.borrow_mut();
            modules.scopes.insert(
                prefix.clone(),
                SourceModules {
                    source_id: Arc::from(id),
                    owner_context: context.as_raw().as_ptr() as usize,
                    host: Arc::clone(&host),
                    bytes: source_bytes,
                    count: source.dependencies.len() + 1,
                },
            );
            modules
                .code
                .insert(module_name.clone(), Arc::from(source.code.as_str()));
            for (name, code) in &source.dependencies {
                let name = normalize_module("", name)?;
                if modules
                    .code
                    .insert(format!("{prefix}:{name}"), Arc::from(code.as_str()))
                    .is_some()
                {
                    return Err(QuickJsError::InvalidInput(
                        "duplicate normalized module name".into(),
                    ));
                }
            }
        }
        let timers = Rc::new(RefCell::new(TimerQueue::new(id, &context)));
        let _timer_operation = TimerOperation::begin(&timers, &self.control)?;
        let spider = context.with(|ctx| {
            bind_host(&ctx, host, Rc::clone(&self.control), Rc::clone(&timers))
                .map_err(|e| js_error(&ctx, e))?;
            let mut jobs = 0;
            let value: Value = if source.entry == QuickJsEntry::GlobalSpider {
                ctx.eval::<(), _>(source.code.as_str())
                    .map_err(|e| js_error(&ctx, e))?;
                ctx.globals()
                    .get("__JS_SPIDER__")
                    .map_err(|e| js_error(&ctx, e))?
            } else {
                let module = Module::declare(ctx.clone(), module_name, source.code.as_bytes())
                    .map_err(|e| js_error(&ctx, e))?;
                let (module, promise) = module.eval().map_err(|e| js_error(&ctx, e))?;
                settle(
                    &ctx,
                    promise.into_value(),
                    &self.control,
                    &timers,
                    &mut jobs,
                )?;
                let export = if source.entry == QuickJsEntry::CatVodFactory {
                    "__jsEvalReturn"
                } else {
                    "default"
                };
                if source.entry == QuickJsEntry::CatVodFactory {
                    let http: Function =
                        ctx.globals().get("http").map_err(|e| js_error(&ctx, e))?;
                    ctx.globals()
                        .set("req", http)
                        .map_err(|e| js_error(&ctx, e))?;
                }
                let value: Value = module.get(export).map_err(|e| js_error(&ctx, e))?;
                if let Some(factory) = value.as_function() {
                    factory
                        .call::<_, Value>(())
                        .map_err(|e| js_error(&ctx, e))?
                } else if source.entry == QuickJsEntry::CatVodFactory {
                    return Err(QuickJsError::InvalidInput(
                        "__jsEvalReturn must be a function".into(),
                    ));
                } else {
                    value
                }
            };
            let value = settle(&ctx, value, &self.control, &timers, &mut jobs)?;
            let spider = value.into_object().ok_or_else(|| {
                QuickJsError::InvalidInput("crawler entry must return an object".into())
            })?;
            let catvod = source.entry == QuickJsEntry::CatVodFactory;
            if catvod {
                spider.set("is_cat", true).map_err(|e| js_error(&ctx, e))?;
            }
            // Setters/proxy traps on is_cat may enqueue jobs too.
            drain_jobs(&ctx, &self.control, &timers, &mut jobs)?;
            Ok(Persistent::save(&ctx, spider))
        })?;
        self.sources.insert(
            id.into(),
            SourceContext {
                spider,
                context,
                timers: Rc::clone(&timers),
                prefix,
                catvod: source.entry == QuickJsEntry::CatVodFactory,
                spider_key: source.spider_key,
            },
        );
        Ok(QuickJsOutput::Undefined)
    }
    fn call(&self, id: &str, method: &QuickJsMethod) -> Result<QuickJsOutput, QuickJsError> {
        let source = self
            .sources
            .get(id)
            .ok_or_else(|| QuickJsError::NotLoaded(id.into()))?;
        let arguments = method.arguments(source.catvod, &source.spider_key)?;
        let timers = Rc::clone(&source.timers);
        let _timer_operation = TimerOperation::begin(&timers, &self.control)?;
        source.context.with(|ctx| {
            check_control(&self.control)?;
            let spider = source
                .spider
                .clone()
                .restore(&ctx)
                .map_err(|e| js_error(&ctx, e))?;
            let function: Value = spider.get(method.name()).map_err(|e| js_error(&ctx, e))?;
            let function = function
                .into_function()
                .ok_or_else(|| QuickJsError::MissingMethod(method.name().into()))?;
            let array = ctx
                .json_parse(arguments)
                .map_err(|e| js_error(&ctx, e))?
                .into_array()
                .ok_or_else(|| QuickJsError::InvalidInput("arguments are not an array".into()))?;
            let mut args = Args::new(ctx.clone(), array.len());
            args.this(spider).map_err(|e| js_error(&ctx, e))?;
            for index in 0..array.len() {
                args.push_arg(array.get::<Value>(index).map_err(|e| js_error(&ctx, e))?)
                    .map_err(|e| js_error(&ctx, e))?;
            }
            let value = function
                .call_arg::<Value>(args)
                .map_err(|e| js_error(&ctx, e))?;
            let mut jobs = 0;
            let value = settle(&ctx, value, &self.control, &timers, &mut jobs)?;
            // JSON.stringify can execute getters/toJSON and create jobs too.
            let result = output(&ctx, value)?;
            drain_jobs(&ctx, &self.control, &timers, &mut jobs)?;
            check_control(&self.control)?;
            Ok(result)
        })
    }
}

fn check_control(control: &Control) -> Result<(), QuickJsError> {
    control
        .borrow()
        .as_ref()
        .ok_or_else(|| QuickJsError::Worker("missing call budget".into()))?
        .check_js()
}
fn settle<'js>(
    ctx: &Ctx<'js>,
    mut value: Value<'js>,
    control: &Control,
    timers: &Timers,
    jobs: &mut usize,
) -> Result<Value<'js>, QuickJsError> {
    loop {
        check_control(control)?;
        let Some(promise) = value.as_promise() else {
            return Ok(value);
        };
        if let Some(result) = promise.result::<Value>() {
            value = result.map_err(|e| js_error(ctx, e))?;
        } else if !step_job(ctx, control, jobs)?
            && !step_timer(ctx, control, timers, jobs)?
            && !wait_for_timer(ctx, control, timers)?
        {
            return Err(QuickJsError::PendingPromise);
        }
    }
}
fn drain_jobs(
    ctx: &Ctx<'_>,
    control: &Control,
    timers: &Timers,
    jobs: &mut usize,
) -> Result<(), QuickJsError> {
    loop {
        check_control(control)?;
        // SAFETY: Context::with holds the owner runtime lock; the runtime belongs
        // to this worker and all native callbacks are panic-contained below.
        let pending = unsafe { qjs::JS_IsJobPending(qjs::JS_GetRuntime(ctx.as_raw().as_ptr())) };
        if pending {
            step_job(ctx, control, jobs)?;
        } else if !step_timer(ctx, control, timers, jobs)? {
            // Do not wait for future timers once the crawler's result is ready.
            // TimerOperation clears them before another source/request can run.
            return Ok(());
        }
    }
}
fn step_job(ctx: &Ctx<'_>, control: &Control, jobs: &mut usize) -> Result<bool, QuickJsError> {
    check_control(control)?;
    if *jobs >= MAX_QUICKJS_JOBS {
        return Err(QuickJsError::JobLimit);
    }
    let mut job_context = std::ptr::null_mut();
    // SAFETY: We step only while Context::with owns this runtime. The public
    // rquickjs 0.15 drain_jobs/Promise::finish APIs are unbounded; a single native
    // job step is needed to enforce a count as well as an interrupt deadline.
    let result = unsafe {
        qjs::JS_ExecutePendingJob(qjs::JS_GetRuntime(ctx.as_raw().as_ptr()), &mut job_context)
    };
    check_control(control)?;
    if result < 0 {
        if let Some(raw) = NonNull::new(job_context) {
            // SAFETY: QuickJS returns the context of the failed job from the same
            // locked runtime. from_raw takes an additional context reference.
            let failed_context = unsafe { Ctx::from_raw(raw) };
            return Err(js_error(&failed_context, rquickjs::Error::Exception));
        }
        return Err(QuickJsError::JavaScript("pending job failed".into()));
    }
    if result != 0 {
        *jobs += 1;
    }
    Ok(result != 0)
}
fn output<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<QuickJsOutput, QuickJsError> {
    if value.is_undefined() {
        return Ok(QuickJsOutput::Undefined);
    }
    if value.is_function() || value.is_symbol() || value.is_big_int() {
        return Err(QuickJsError::Unsupported(
            "non-JSON crawler return value".into(),
        ));
    }
    let json = ctx
        .json_stringify(value)
        .map_err(|e| js_error(ctx, e))?
        .ok_or_else(|| QuickJsError::Unsupported("non-JSON crawler return value".into()))?;
    let text = bounded_js_string(ctx, json, MAX_QUICKJS_JSON_BYTES)?;
    let value =
        serde_json::from_str(&text).map_err(|e| QuickJsError::InvalidInput(e.to_string()))?;
    Ok(QuickJsOutput::Json(value))
}
fn bounded_js_string(
    ctx: &Ctx<'_>,
    string: rquickjs::String<'_>,
    limit: usize,
) -> Result<String, QuickJsError> {
    let bytes = string.to_cstring().map_err(|e| js_error(ctx, e))?;
    check_size(bytes.len(), limit)?;
    let bytes = bytes
        .validate()
        .map_err(|e| QuickJsError::InvalidInput(e.to_string()))?;
    Ok(bytes.as_str().to_owned())
}
fn js_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> QuickJsError {
    if !matches!(error, rquickjs::Error::Exception) {
        return QuickJsError::JavaScript(short_error(&error.to_string()));
    }
    let exception = ctx.catch();
    let message = if let Some(string) = exception.as_string() {
        bounded_js_string(ctx, string.clone(), MAX_ERROR_BYTES).ok()
    } else if let Some(object) = exception.as_object() {
        object.get::<_, Value>("message").ok().and_then(|v| {
            v.into_string()
                .and_then(|s| bounded_js_string(ctx, s, MAX_ERROR_BYTES).ok())
        })
    } else {
        None
    };
    QuickJsError::JavaScript(
        message.unwrap_or_else(|| "JavaScript exception (message unavailable)".into()),
    )
}
fn short_error(s: &str) -> String {
    let end = s
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|&i| i <= MAX_ERROR_BYTES)
        .last()
        .unwrap_or(0);
    if s.len() <= MAX_ERROR_BYTES {
        s.into()
    } else {
        s[..end].into()
    }
}

const HOST_BOOTSTRAP: &str = r#"
(() => {
    const call = globalThis.__tvboxHostCall;
    const invoke = (name, args) => JSON.parse(call(name, JSON.stringify(args)));
    const request = (url, options = {}) => {
        if (typeof url !== 'string' || !options || typeof options !== 'object' || Array.isArray(options))
            throw new TypeError('req requires a URL string and options object');
        const { complete, ...plain } = options;
        const result = invoke('req', [url, plain]);
        if (complete !== undefined) {
            if (typeof complete !== 'function') throw new TypeError('complete must be a function');
            complete(result);
            return undefined;
        }
        return result;
    };
    globalThis._http = request;
    globalThis.req = (url, options = {}) => request(url, {...options, async: false});
    globalThis.http = (url, options = {}) => options.async === false
        ? request(url, options) : Promise.resolve().then(() => request(url, options));
    for (const name of ['pd','pdfh','pdfa','pdfla','joinUrl','aesX','rsaX','rsaEncrypt','rsaDecrypt',
                         'getProxy','js2Proxy','s2t','t2s'])
        globalThis[name] = (...args) => invoke(name, args);
    globalThis.local = Object.fromEntries(['get','set','delete'].map(name =>
        [name, (...args) => invoke('local.' + name, args)]));
    globalThis.console = Object.fromEntries(['log','info','debug','warn','error'].map(name =>
        [name, (...args) => { invoke('console.' + name, args); }]));
    const schedule = globalThis.__tvboxTimerSchedule;
    const clear = globalThis.__tvboxTimerClear;
    const timer = (callback, delay, repeat, args) => {
        if (typeof callback !== 'function') throw new TypeError('timer callback must be a function; string evaluation is unsupported');
        const number = Number(delay);
        return schedule(callback, Number.isFinite(number) ? Math.max(0, Math.min(2147483647, Math.floor(number))) : 0,
                        repeat, args);
    };
    globalThis.setTimeout = (callback, delay = 0, ...args) => timer(callback, delay, false, args);
    globalThis.setInterval = (callback, delay = 0, ...args) => timer(callback, delay, true, args);
    globalThis.clearTimeout = globalThis.clearInterval = id => {
        const number = Number(id);
        clear(Number.isInteger(number) && number > 0 && number <= 4294967295 ? number : 0);
    };
})();
"#;
fn bind_timers<'js>(ctx: &Ctx<'js>, timers: Timers, control: Control) -> rquickjs::Result<()> {
    let queue = Rc::clone(&timers);
    let budget_control = Rc::clone(&control);
    let schedule = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              callback: Function<'js>,
              delay: f64,
              repeat: bool,
              args: rquickjs::Array<'js>|
              -> rquickjs::Result<u32> {
            let schedule = || -> Result<u32, QuickJsError> {
                let budget = active_budget(&budget_control)?;
                queue.borrow().check_owner(&ctx, &budget)?;
                check_size(args.len(), MAX_QUICKJS_TIMER_ARGS)?;
                let mut values = Vec::with_capacity(args.len());
                // Array getters can execute JS, including scheduling timers. Do not
                // keep a queue borrow during any QuickJS access/conversion.
                for index in 0..args.len() {
                    let value = args.get::<Value>(index).map_err(|e| js_error(&ctx, e))?;
                    values.push(Persistent::save(&ctx, value));
                }
                let milliseconds = if delay.is_finite() {
                    delay.clamp(0.0, 2147483647.0).floor() as u64
                } else {
                    0
                };
                let delay = Duration::from_millis(if repeat {
                    milliseconds.max(1)
                } else {
                    milliseconds
                });
                let callback = Persistent::save(&ctx, callback);
                let mut queue = queue.borrow_mut();
                queue.check_owner(&ctx, &budget)?;
                if queue.entries.len() >= MAX_QUICKJS_TIMERS {
                    return Err(QuickJsError::InvalidInput(
                        "pending timer limit (64) exceeded".into(),
                    ));
                }
                let id = queue
                    .next_id
                    .checked_add(1)
                    .ok_or_else(|| QuickJsError::InvalidInput("timer ID space exhausted".into()))?;
                queue.next_id = id;
                queue.entries.insert(
                    id,
                    TimerEntry {
                        callback,
                        args: values,
                        due: Instant::now() + delay,
                        interval: repeat.then_some(delay),
                    },
                );
                Ok(id)
            };
            schedule().map_err(|e| Exception::throw_message(&ctx, &short_error(&e.to_string())))
        },
    )?;
    let clear = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, id: u32| -> rquickjs::Result<()> {
            let clear = || -> Result<(), QuickJsError> {
                let budget = active_budget(&control)?;
                let mut queue = timers.borrow_mut();
                queue.check_owner(&ctx, &budget)?;
                queue.entries.remove(&id);
                Ok(())
            };
            clear().map_err(|e| Exception::throw_message(&ctx, &short_error(&e.to_string())))
        },
    )?;
    ctx.globals().set("__tvboxTimerSchedule", schedule)?;
    ctx.globals().set("__tvboxTimerClear", clear)
}
fn host_error(error: QuickJsHostError) -> QuickJsError {
    match error {
        QuickJsHostError::Unsupported(name) => QuickJsError::Unsupported(format!(
            "unsupported host capability: {}",
            short_error(&name)
        )),
        QuickJsHostError::Failed(message) => {
            QuickJsError::JavaScript(format!("host failure: {}", short_error(&message)))
        }
        QuickJsHostError::Cancelled => QuickJsError::Cancelled,
        QuickJsHostError::Timeout => QuickJsError::Timeout,
    }
}
fn bind_host(
    ctx: &Ctx<'_>,
    host: Arc<dyn QuickJsHost>,
    control: Control,
    timers: Timers,
) -> rquickjs::Result<()> {
    bind_timers(ctx, timers, Rc::clone(&control))?;
    let function = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>,
              name: rquickjs::String<'_>,
              payload: rquickjs::String<'_>|
              -> rquickjs::Result<String> {
            let run = || -> Result<String, QuickJsError> {
                let name = bounded_js_string(&ctx, name, MAX_NAME_BYTES)?;
                let payload = bounded_js_string(&ctx, payload, MAX_QUICKJS_JSON_BYTES)?;
                let args: Vec<JsonValue> = serde_json::from_str(&payload)
                    .map_err(|e| QuickJsError::InvalidInput(e.to_string()))?;
                let context = control.borrow().as_ref().cloned().ok_or_else(|| {
                    QuickJsError::Worker("host called without active request".into())
                })?;
                context.check_js()?;
                // Adapters can panic, but must never unwind through the QuickJS C ABI.
                let result = catch_unwind(AssertUnwindSafe(|| match name.as_str() {
                    "req" => {
                        let url = args.first().and_then(JsonValue::as_str).ok_or_else(|| {
                            QuickJsHostError::Failed("req URL must be a string".into())
                        })?;
                        let options = args.get(1).filter(|v| v.is_object()).ok_or_else(|| {
                            QuickJsHostError::Failed("req options must be an object".into())
                        })?;
                        host.req(&context, url, options)
                    }
                    "aesX" | "rsaX" | "rsaEncrypt" | "rsaDecrypt" => {
                        host.crypto(&context, &name, &args)
                    }
                    "pd" | "pdfh" | "pdfa" | "pdfla" | "joinUrl" => {
                        host.parse(&context, &name, &args)
                    }
                    "getProxy" | "js2Proxy" | "local.get" | "local.set" | "local.delete"
                    | "s2t" | "t2s" => host.other(&context, &name, &args),
                    name if name.starts_with("console.") => {
                        host.log(&context, &name[8..], &args);
                        Ok(JsonValue::Null)
                    }
                    _ => Err(QuickJsHostError::Unsupported(name.clone())),
                }))
                .map_err(|_| QuickJsError::Worker("host adapter panicked".into()))?;
                context.check_js()?;
                let result = result.map_err(host_error)?;
                bounded_json(&result)
            };
            run().map_err(|e| Exception::throw_message(&ctx, &short_error(&e.to_string())))
        },
    )?;
    ctx.globals().set("__tvboxHostCall", function)?;
    ctx.eval::<(), _>(HOST_BOOTSTRAP)
}

struct BoundedWriter {
    bytes: Vec<u8>,
    exceeded: bool,
}
impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > MAX_QUICKJS_JSON_BYTES {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "JSON size limit exceeded",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn bounded_json<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, QuickJsError> {
    let mut writer = BoundedWriter {
        bytes: Vec::new(),
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer(&mut writer, value) {
        return Err(if writer.exceeded {
            QuickJsError::TooLarge {
                size: MAX_QUICKJS_JSON_BYTES + 1,
                limit: MAX_QUICKJS_JSON_BYTES,
            }
        } else {
            QuickJsError::InvalidInput(error.to_string())
        });
    }
    String::from_utf8(writer.bytes).map_err(|e| QuickJsError::InvalidInput(e.to_string()))
}

fn check_size(size: usize, limit: usize) -> Result<(), QuickJsError> {
    if size > limit {
        Err(QuickJsError::TooLarge { size, limit })
    } else {
        Ok(())
    }
}
fn validate_name(name: &str) -> Result<(), QuickJsError> {
    check_size(name.len(), MAX_NAME_BYTES)?;
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(QuickJsError::InvalidInput(
            "empty or control-character source/module name".into(),
        ));
    }
    Ok(())
}
fn validate_code(code: &str) -> Result<(), QuickJsError> {
    check_size(code.len(), MAX_QUICKJS_MODULE_BYTES)?;
    if code.is_empty() {
        return Err(QuickJsError::InvalidInput("empty source module".into()));
    }
    if code.starts_with("//bb") || code.starts_with("//DRPY") {
        return Err(QuickJsError::Unsupported(
            "legacy QuickJS bytecode is version-specific and unsafe to load".into(),
        ));
    }
    Ok(())
}

/// Inline, stateful foreground execution for a single-core device. This type is
/// deliberately !Send/!Sync: construct, call, and drop it on the same Rust owner
/// thread. It creates zero background workers and never uses Java scheduling.
/// The caller decides when foreground work may block its thread; this is not a
/// hidden UI-thread fallback in QuickJsPool. All runtime/JSON/job limits still
/// apply, and cancellation can be signalled by another thread via the token.
pub struct QuickJsForeground {
    runtime: Option<WorkerRuntime>,
    host: Arc<dyn QuickJsHost>,
    shutdown: CancellationToken,
}
impl QuickJsForeground {
    pub fn new(host: Arc<dyn QuickJsHost>) -> Result<Self, QuickJsError> {
        Ok(Self {
            runtime: Some(WorkerRuntime::new()?),
            host,
            shutdown: CancellationToken::new(),
        })
    }
    pub fn background_worker_count(&self) -> usize {
        0
    }
    pub fn load(
        &mut self,
        source_id: &str,
        source: QuickJsSource,
        cancellation: CancellationToken,
    ) -> Result<QuickJsOutput, QuickJsError> {
        source.validate()?;
        let host = Arc::clone(&self.host);
        self.run(source_id, cancellation, move |owner| {
            owner.load(source_id, source, host)
        })
    }
    pub fn call(
        &mut self,
        source_id: &str,
        method: QuickJsMethod,
        cancellation: CancellationToken,
    ) -> Result<QuickJsOutput, QuickJsError> {
        method.arguments(false, "")?;
        method.retained_input_bytes()?;
        self.run(source_id, cancellation, |owner| {
            owner.call(source_id, &method)
        })
    }
    pub fn unload(
        &mut self,
        source_id: &str,
        cancellation: CancellationToken,
    ) -> Result<QuickJsOutput, QuickJsError> {
        self.run(source_id, cancellation, |owner| {
            owner.unload(source_id);
            Ok(QuickJsOutput::Undefined)
        })
    }
    fn run<F>(
        &mut self,
        source_id: &str,
        cancellation: CancellationToken,
        call: F,
    ) -> Result<QuickJsOutput, QuickJsError>
    where
        F: FnOnce(&mut WorkerRuntime) -> Result<QuickJsOutput, QuickJsError>,
    {
        validate_name(source_id)?;
        if self.shutdown.is_cancelled() {
            return Err(QuickJsError::Shutdown);
        }
        let budget = QuickJsHostContext {
            source_id: Arc::from(source_id),
            deadline: Instant::now() + QUICKJS_TIMEOUT,
            cancellation: cancellation.child_token(),
            shutdown: self.shutdown.clone(),
        };
        budget.check_js()?;
        if self.runtime.is_none() {
            self.runtime = Some(WorkerRuntime::new()?);
        }
        let Some(owner) = self.runtime.as_mut() else {
            return Err(QuickJsError::Worker("QuickJS runtime unavailable".into()));
        };
        *owner.control.borrow_mut() = Some(budget.clone());
        let result = catch_unwind(AssertUnwindSafe(|| call(owner)))
            .unwrap_or_else(|_| Err(QuickJsError::Worker("foreground callback panicked".into())));
        let result = budget.check_js().and(result);
        *owner.control.borrow_mut() = None;
        if result.is_err() {
            self.runtime = None;
        }
        result
    }
    pub fn shutdown(&mut self) {
        self.shutdown.cancel();
        self.runtime = None;
    }
}

struct Job {
    source_id: String,
    command: Command,
    budget: QuickJsHostContext,
    bytes: usize,
    completion: mpsc::SyncSender<Result<QuickJsOutput, QuickJsError>>,
}
enum Command {
    Load(QuickJsSource),
    Call(QuickJsMethod),
    Unload,
}
struct Route {
    worker: usize,
    closing: bool,
}
struct PoolState {
    queues: Vec<VecDeque<Job>>,
    routes: HashMap<String, Route>,
    pending: usize,
    queued_bytes: usize,
    shutdown: bool,
}
struct Shared {
    state: Mutex<PoolState>,
    wake: Condvar,
    shutdown: CancellationToken,
}

/// An asynchronous Rust result handle. Dropping it cancels abandoned work.
pub struct QuickJsTask {
    receiver: mpsc::Receiver<Result<QuickJsOutput, QuickJsError>>,
    cancellation: CancellationToken,
    deadline: Instant,
}
impl QuickJsTask {
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }
    pub fn wait(self) -> Result<QuickJsOutput, QuickJsError> {
        loop {
            match self.receiver.try_recv() {
                Ok(result) => {
                    return if self.cancellation.is_cancelled() {
                        Err(QuickJsError::Cancelled)
                    } else {
                        result
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(QuickJsError::Shutdown),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if Instant::now() >= self.deadline {
                self.cancellation.cancel();
                return Err(QuickJsError::Timeout);
            }
            if self.cancellation.is_cancelled() {
                return Err(QuickJsError::Cancelled);
            }
            match self.receiver.recv_timeout(
                self.deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10)),
            ) {
                Ok(result) => {
                    return if self.cancellation.is_cancelled() {
                        Err(QuickJsError::Cancelled)
                    } else {
                        result
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(QuickJsError::Shutdown),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}
impl Drop for QuickJsTask {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub struct QuickJsPool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}
impl QuickJsPool {
    pub fn new(host: Arc<dyn QuickJsHost>) -> Result<Self, QuickJsError> {
        let cores = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self::for_cores(cores, host)
    }
    /// Zero/one-core devices are explicitly rejected instead of violating the
    /// reserved-core rule or creating a Java/synchronous fallback scheduler.
    pub fn for_cores(cores: usize, host: Arc<dyn QuickJsHost>) -> Result<Self, QuickJsError> {
        let count = cores.saturating_sub(1).min(MAX_QUICKJS_WORKERS);
        if count == 0 {
            return Err(QuickJsError::NoWorkers);
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(PoolState {
                queues: (0..count).map(|_| VecDeque::new()).collect(),
                routes: HashMap::new(),
                pending: 0,
                queued_bytes: 0,
                shutdown: false,
            }),
            wake: Condvar::new(),
            shutdown: CancellationToken::new(),
        });
        let mut pool = Self {
            shared,
            workers: Vec::with_capacity(count),
        };
        for worker in 0..count {
            let shared = Arc::clone(&pool.shared);
            let host = Arc::clone(&host);
            let handle = thread::Builder::new()
                .name(format!("tvbox-quickjs-{worker}"))
                .stack_size(QUICKJS_WORKER_STACK)
                .spawn(move || worker_loop(worker, shared, host))
                .map_err(|e| QuickJsError::Worker(e.to_string()))?;
            pool.workers.push(handle);
        }
        Ok(pool)
    }
    pub fn worker_count(&self) -> usize {
        self.workers.len()
    }
    pub fn load(
        &self,
        source_id: impl Into<String>,
        source: QuickJsSource,
        cancellation: CancellationToken,
    ) -> Result<QuickJsTask, QuickJsError> {
        let bytes = source.validate()?;
        self.submit(source_id.into(), Command::Load(source), bytes, cancellation)
    }
    pub fn call(
        &self,
        source_id: impl Into<String>,
        method: QuickJsMethod,
        cancellation: CancellationToken,
    ) -> Result<QuickJsTask, QuickJsError> {
        let bytes = method
            .arguments(false, "")?
            .len()
            .max(method.retained_input_bytes()?);
        self.submit(source_id.into(), Command::Call(method), bytes, cancellation)
    }
    /// Enqueued after earlier source calls. New calls/loads are rejected until
    /// unloading completes, preventing the same source from straddling workers.
    pub fn unload(
        &self,
        source_id: impl Into<String>,
        cancellation: CancellationToken,
    ) -> Result<QuickJsTask, QuickJsError> {
        self.submit(source_id.into(), Command::Unload, 0, cancellation)
    }
    fn submit(
        &self,
        source_id: String,
        command: Command,
        bytes: usize,
        cancellation: CancellationToken,
    ) -> Result<QuickJsTask, QuickJsError> {
        validate_name(&source_id)?;
        let bytes = bytes.saturating_add(source_id.len());
        let cancellation = cancellation.child_token();
        if cancellation.is_cancelled() {
            return Err(QuickJsError::Cancelled);
        }
        let deadline = Instant::now() + QUICKJS_TIMEOUT;
        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.shutdown {
            return Err(QuickJsError::Shutdown);
        }
        if state.pending >= MAX_QUICKJS_PENDING
            || state.queued_bytes.saturating_add(bytes) > MAX_QUICKJS_QUEUED_BYTES
        {
            return Err(QuickJsError::Busy);
        }
        let worker = if let Some(route) = state.routes.get(&source_id) {
            if route.closing {
                return Err(QuickJsError::Busy);
            }
            route.worker
        } else {
            if !matches!(command, Command::Load(_)) {
                return Err(QuickJsError::NotLoaded(source_id));
            }
            let mut counts = vec![0; self.workers.len()];
            for route in state.routes.values() {
                counts[route.worker] += 1;
            }
            let Some((worker, count)) = counts.iter().enumerate().min_by_key(|(_, count)| *count)
            else {
                return Err(QuickJsError::NoWorkers);
            };
            if *count >= MAX_QUICKJS_CONTEXTS_PER_WORKER {
                return Err(QuickJsError::Busy);
            }
            state.routes.insert(
                source_id.clone(),
                Route {
                    worker,
                    closing: false,
                },
            );
            worker
        };
        if matches!(command, Command::Unload) {
            let Some(route) = state.routes.get_mut(&source_id) else {
                return Err(QuickJsError::NotLoaded(source_id));
            };
            route.closing = true;
        }
        let (completion, receiver) = mpsc::sync_channel(1);
        let budget = QuickJsHostContext {
            source_id: Arc::from(source_id.as_str()),
            deadline,
            cancellation: cancellation.clone(),
            shutdown: self.shared.shutdown.clone(),
        };
        state.queues[worker].push_back(Job {
            source_id,
            command,
            budget,
            bytes,
            completion,
        });
        state.pending += 1;
        state.queued_bytes += bytes;
        self.shared.wake.notify_all();
        Ok(QuickJsTask {
            receiver,
            cancellation,
            deadline,
        })
    }
    pub fn shutdown(&self) {
        self.shared.shutdown.cancel();
        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.shutdown = true;
        for queue in &mut state.queues {
            for job in queue.drain(..) {
                let _ = job.completion.send(Err(QuickJsError::Shutdown));
            }
        }
        state.pending = 0;
        state.queued_bytes = 0;
        state.routes.clear();
        self.shared.wake.notify_all();
    }
}
impl Drop for QuickJsPool {
    fn drop(&mut self) {
        self.shutdown();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}
fn worker_loop(worker: usize, shared: Arc<Shared>, host: Arc<dyn QuickJsHost>) {
    // Runtime/Context are deliberately !Send with the selected rquickjs features.
    let mut runtime: Option<WorkerRuntime> = None;
    loop {
        let job = {
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(job) = state.queues[worker].pop_front() {
                    state.pending -= 1;
                    state.queued_bytes -= job.bytes;
                    break job;
                }
                state = shared.wake.wait(state).unwrap_or_else(|p| p.into_inner());
            }
        };
        let unload = matches!(job.command, Command::Unload);
        let result = catch_unwind(AssertUnwindSafe(|| {
            job.budget.check_js()?;
            if runtime.is_none() {
                if !matches!(job.command, Command::Load(_) | Command::Unload) {
                    return Err(QuickJsError::NotLoaded(job.source_id.clone()));
                }
                runtime = Some(WorkerRuntime::new()?);
            }
            let Some(owner) = runtime.as_mut() else {
                return Err(QuickJsError::Worker("QuickJS runtime unavailable".into()));
            };
            *owner.control.borrow_mut() = Some(job.budget.clone());
            let result = match job.command {
                Command::Load(source) => owner.load(&job.source_id, source, Arc::clone(&host)),
                Command::Call(method) => owner.call(&job.source_id, &method),
                Command::Unload => {
                    owner.unload(&job.source_id);
                    Ok(QuickJsOutput::Undefined)
                }
            };
            let budget_result = job.budget.check_js();
            *owner.control.borrow_mut() = None;
            budget_result?;
            result
        }))
        .unwrap_or_else(|_| Err(QuickJsError::Worker("owner callback panicked".into())));
        if result.is_err() {
            // Dropping ALL contexts and their runtime is the only reliable way
            // to remove jobs retained by a cancelled source on a shared runtime.
            runtime = None;
        }
        if unload {
            shared
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .routes
                .remove(&job.source_id);
        }
        let _ = job.completion.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn token() -> CancellationToken {
        CancellationToken::new()
    }
    fn pool(cores: usize) -> QuickJsPool {
        QuickJsPool::for_cores(cores, Arc::new(UnsupportedQuickJsHost)).unwrap()
    }
    fn load(pool: &QuickJsPool, id: &str, code: &str) {
        pool.load(id, QuickJsSource::es_module("main.js", code), token())
            .unwrap()
            .wait()
            .unwrap();
    }
    fn call(pool: &QuickJsPool, id: &str, method: QuickJsMethod) -> JsonValue {
        match pool.call(id, method, token()).unwrap().wait().unwrap() {
            QuickJsOutput::Json(value) => value,
            QuickJsOutput::Undefined => panic!("unexpected undefined"),
        }
    }

    #[test]
    fn real_methods_preserve_shapes_this_and_structured_ext() {
        let pool = pool(2);
        load(
            &pool,
            "one",
            r#"export default () => ({
            init(ext) { this.ext = ext; },
            async home(filter) { await Promise.resolve(); return {filter, ext:this.ext}; },
            homeVod() { return JSON.stringify({list:[{vod_id:'1'}]}); },
            category(tid, page, filter, extend) { return [tid,page,filter,extend]; },
            detail(id) { return id; }, search(key, quick) { return [key,quick]; },
            play(flag,id,vips) { return {flag,id,vips}; }, proxy(params) { return [200,'text/plain',params,{x:'y'}]; },
            sniffer() { return true; }, isVideo(url) { return url.endsWith('.mp4'); }
        });"#,
        );
        assert_eq!(
            pool.call(
                "one",
                QuickJsMethod::init_ext(r#"{"nested":[1,true,{"x":"中"}],"null":null}"#).unwrap(),
                token()
            )
            .unwrap()
            .wait()
            .unwrap(),
            QuickJsOutput::Undefined
        );
        assert_eq!(
            call(&pool, "one", QuickJsMethod::Home { filter: true }),
            json!({"filter":true,"ext":{"nested":[1,true,{"x":"中"}],"null":null}})
        );
        assert_eq!(
            call(&pool, "one", QuickJsMethod::HomeVod),
            json!("{\"list\":[{\"vod_id\":\"1\"}]}")
        );
        assert_eq!(
            call(
                &pool,
                "one",
                QuickJsMethod::Category {
                    tid: "t".into(),
                    page: "2".into(),
                    filter: false,
                    extend: json!({"genre":["a","b"]})
                }
            ),
            json!(["t","2",false,{"genre":["a","b"]}])
        );
        assert_eq!(
            call(
                &pool,
                "one",
                QuickJsMethod::Detail {
                    ids: vec!["first".into(), "ignored".into()]
                }
            ),
            json!("first")
        );
        assert_eq!(
            call(
                &pool,
                "one",
                QuickJsMethod::Search {
                    key: "movie".into(),
                    quick: true
                }
            ),
            json!(["movie", true])
        );
        assert_eq!(
            call(
                &pool,
                "one",
                QuickJsMethod::Play {
                    flag: "f".into(),
                    id: "i".into(),
                    vip_flags: vec!["v".into()]
                }
            ),
            json!({"flag":"f","id":"i","vips":["v"]})
        );
        assert_eq!(
            call(
                &pool,
                "one",
                QuickJsMethod::Proxy {
                    params: json!({"a":"b"})
                }
            ),
            json!([200,"text/plain",{"a":"b"},{"x":"y"}])
        );
        assert_eq!(call(&pool, "one", QuickJsMethod::Sniffer), json!(true));
        assert_eq!(
            call(
                &pool,
                "one",
                QuickJsMethod::IsVideo {
                    url: "x.mp4".into()
                }
            ),
            json!(true)
        );
        assert_eq!(
            QuickJsMethod::init_ext("not JSON").unwrap(),
            QuickJsMethod::Init {
                ext: json!("not JSON")
            }
        );
        assert_eq!(
            QuickJsMethod::init_ext("[1,true,null]").unwrap(),
            QuickJsMethod::Init {
                ext: json!([1, true, null])
            }
        );
    }

    #[derive(Default)]
    struct EchoHost {
        calls: Mutex<Vec<(String, String, String)>>,
    }
    impl QuickJsHost for EchoHost {
        fn req(
            &self,
            context: &QuickJsHostContext,
            url: &str,
            options: &JsonValue,
        ) -> Result<JsonValue, QuickJsHostError> {
            context.check()?;
            self.calls.lock().unwrap().push((
                context.source_id.to_string(),
                url.into(),
                thread::current().name().unwrap_or("").into(),
            ));
            Ok(
                json!({"ok":true,"status":201,"url":url,"headers":{"real":"value"},"content":options}),
            )
        }
        fn crypto(
            &self,
            _: &QuickJsHostContext,
            operation: &str,
            args: &[JsonValue],
        ) -> Result<JsonValue, QuickJsHostError> {
            Ok(json!([operation, args]))
        }
        fn parse(
            &self,
            _: &QuickJsHostContext,
            operation: &str,
            args: &[JsonValue],
        ) -> Result<JsonValue, QuickJsHostError> {
            Ok(json!([operation, args]))
        }
        fn other(
            &self,
            _: &QuickJsHostContext,
            operation: &str,
            args: &[JsonValue],
        ) -> Result<JsonValue, QuickJsHostError> {
            Ok(json!([operation, args]))
        }
    }
    #[test]
    fn host_req_crypto_parse_and_callback_http_are_real_adapter_calls() {
        let host = Arc::new(EchoHost::default());
        let pool = QuickJsPool::for_cores(2, host.clone()).unwrap();
        load(
            &pool,
            "host",
            r#"export default {
            async home() {
                const a=req('https://test.invalid',{method:'post',data:{a:[1,true]},headers:{x:'v'},buffer:2});
                const b=await http('https://test.invalid/async');
                let c; _http('https://test.invalid/callback',{complete:value=>{c=value.status}});
                return {a,b,c,crypto:aesX('CBC',true,'x',false,'key','iv',true),parse:pdfa('<p/>','p'),local:local.get('ns','key')};
            }
        };"#,
        );
        let value = call(&pool, "host", QuickJsMethod::Home { filter: false });
        assert_eq!(
            value["a"]["content"],
            json!({"method":"post","data":{"a":[1,true]},"headers":{"x":"v"},"buffer":2,"async":false})
        );
        assert_eq!(value["b"]["status"], 201);
        assert_eq!(value["c"], 201);
        assert_eq!(
            value["crypto"],
            json!(["aesX", ["CBC", true, "x", false, "key", "iv", true]])
        );
        assert_eq!(value["parse"], json!(["pdfa", ["<p/>", "p"]]));
        assert_eq!(value["local"], json!(["local.get", ["ns", "key"]]));
        let calls = host.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls
            .iter()
            .all(|(id, _, owner)| id == "host" && owner == "tvbox-quickjs-0"));
    }

    #[test]
    fn catvod_factory_config_proxy_and_req_promise_shape() {
        let pool = QuickJsPool::for_cores(2, Arc::new(EchoHost::default())).unwrap();
        let source = QuickJsSource::es_module("cat.js", r#"export function __jsEvalReturn() { return {
            init(config) { this.config=config; },
            async home() { return {config:this.config,cat:this.is_cat,response:await req('https://cat.invalid').then(x=>x.status)}; },
            proxy(parts,headers) { return {parts,headers}; }
        }; }"#).with_entry(QuickJsEntry::CatVodFactory).with_spider_key("JexistingJavaMD5");
        pool.load("cat", source, token()).unwrap().wait().unwrap();
        pool.call(
            "cat",
            QuickJsMethod::Init {
                ext: json!({"deep":{"arr":[1,2]}}),
            },
            token(),
        )
        .unwrap()
        .wait()
        .unwrap();
        assert_eq!(
            call(&pool, "cat", QuickJsMethod::Home { filter: false }),
            json!({"config":{"stype":3,"skey":"JexistingJavaMD5","ext":{"deep":{"arr":[1,2]}}},"cat":true,"response":201})
        );
        assert_eq!(
            call(
                &pool,
                "cat",
                QuickJsMethod::Proxy {
                    params: json!({"from":"catvod","url":"a/b/","header":"{\"x\":\"y\"}"})
                }
            ),
            json!({"parts":["a","b"],"headers":{"x":"y"}})
        );
    }

    #[test]
    fn explicit_modules_and_context_globals_are_isolated_on_one_runtime() {
        let pool = pool(2);
        for id in ["a", "b"] {
            let mut source = QuickJsSource::es_module(
                "dir/main.js",
                r#"
                import {next} from './helper.js';
                globalThis.counter=0;
                export default {home(){ return [++globalThis.counter,next()]; }};
            "#,
            );
            source.dependencies.insert(
                "dir/helper.js".into(),
                "let n=0; export const next=()=>++n;".into(),
            );
            pool.load(id, source, token()).unwrap().wait().unwrap();
        }
        assert_eq!(
            call(&pool, "a", QuickJsMethod::Home { filter: false }),
            json!([1, 1])
        );
        assert_eq!(
            call(&pool, "a", QuickJsMethod::Home { filter: false }),
            json!([2, 2])
        );
        assert_eq!(
            call(&pool, "b", QuickJsMethod::Home { filter: false }),
            json!([1, 1])
        );
        let source = QuickJsSource::es_module(
            "legacy.js",
            "globalThis.__JS_SPIDER__={home(){return 'global'}};",
        )
        .with_entry(QuickJsEntry::GlobalSpider);
        pool.load("legacy", source, token())
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(
            call(&pool, "legacy", QuickJsMethod::Home { filter: false }),
            json!("global")
        );
    }

    #[test]
    fn same_source_submission_order_is_fifo_and_success_drains_jobs() {
        let pool = pool(2);
        load(&pool, "fifo", "let n=0; export default {home(){ const value=++n; Promise.resolve().then(()=>{n++}); return value; }};");
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                pool.call("fifo", QuickJsMethod::Home { filter: false }, token())
                    .unwrap()
            })
            .collect();
        for (index, task) in tasks.into_iter().enumerate() {
            assert_eq!(
                task.wait().unwrap(),
                QuickJsOutput::Json(json!(index * 2 + 1))
            );
        }
    }

    #[derive(Default)]
    struct ParallelHost {
        entered: Mutex<usize>,
        ready: Condvar,
        active: AtomicUsize,
        maximum: AtomicUsize,
    }
    impl QuickJsHost for ParallelHost {
        fn req(
            &self,
            context: &QuickJsHostContext,
            _: &str,
            _: &JsonValue,
        ) -> Result<JsonValue, QuickJsHostError> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
            let mut entered = self.entered.lock().unwrap();
            *entered += 1;
            self.ready.notify_all();
            while *entered < 2 {
                context.check()?;
                entered = self
                    .ready
                    .wait_timeout(entered, Duration::from_millis(10))
                    .unwrap()
                    .0;
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!({"ok":true}))
        }
    }
    #[test]
    fn different_sources_execute_in_parallel_on_fixed_owner_workers() {
        let host = Arc::new(ParallelHost::default());
        let pool = QuickJsPool::for_cores(3, host.clone()).unwrap();
        for id in ["a", "b"] {
            load(
                &pool,
                id,
                "export default {home(){return req('parallel')}};",
            );
        }
        let a = pool
            .call("a", QuickJsMethod::Home { filter: false }, token())
            .unwrap();
        let b = pool
            .call("b", QuickJsMethod::Home { filter: false }, token())
            .unwrap();
        assert_eq!(a.wait().unwrap(), QuickJsOutput::Json(json!({"ok":true})));
        assert_eq!(b.wait().unwrap(), QuickJsOutput::Json(json!({"ok":true})));
        assert_eq!(host.maximum.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn catvod_setter_jobs_drain_and_gc_callbacks_are_not_installed() {
        let pool = pool(2);
        let source = QuickJsSource::es_module(
            "cat.js",
            r#"export function __jsEvalReturn(){return {
            set is_cat(value){ Promise.resolve().then(()=>{this.ready=value}); },
            home(){ return [this.ready,typeof WeakRef,typeof FinalizationRegistry]; }
        }}"#,
        )
        .with_entry(QuickJsEntry::CatVodFactory)
        .with_spider_key("Jkey");
        pool.load("cat", source, token()).unwrap().wait().unwrap();
        assert_eq!(
            call(&pool, "cat", QuickJsMethod::Home { filter: false }),
            json!([true, "undefined", "undefined"])
        );
    }

    #[test]
    fn ten_sources_balance_on_three_owner_workers_without_affinity_changes() {
        let pool = pool(4);
        for n in 0..10 {
            load(
                &pool,
                &n.to_string(),
                "let n=0; export default {home(){return ++n}};",
            );
        }
        let first_routes: HashMap<String, usize> = pool
            .shared
            .state
            .lock()
            .unwrap()
            .routes
            .iter()
            .map(|(id, route)| (id.clone(), route.worker))
            .collect();
        let mut counts = [0usize; 3];
        for &worker in first_routes.values() {
            counts[worker] += 1;
        }
        assert_eq!(counts, [4, 3, 3]);
        for n in 0..10 {
            assert_eq!(
                call(&pool, &n.to_string(), QuickJsMethod::Home { filter: false }),
                json!(1)
            );
            assert_eq!(
                call(&pool, &n.to_string(), QuickJsMethod::Home { filter: false }),
                json!(2)
            );
        }
        assert!(pool
            .shared
            .state
            .lock()
            .unwrap()
            .routes
            .iter()
            .all(|(id, route)| first_routes[id] == route.worker));
    }

    #[test]
    fn single_core_foreground_owner_preserves_init_without_background_threads() {
        let mut foreground = QuickJsForeground::new(Arc::new(UnsupportedQuickJsHost)).unwrap();
        assert_eq!(foreground.background_worker_count(), 0);
        foreground.load("single",QuickJsSource::es_module("main.js",
            "export default {init(ext){this.ext=ext;this.n=0},home(){return [this.ext,++this.n]}};"),token()).unwrap();
        foreground
            .call(
                "single",
                QuickJsMethod::Init {
                    ext: json!({"nested":[1,true]}),
                },
                token(),
            )
            .unwrap();
        assert_eq!(
            foreground
                .call("single", QuickJsMethod::Home { filter: false }, token())
                .unwrap(),
            QuickJsOutput::Json(json!([{"nested":[1,true]},1]))
        );
        assert_eq!(
            foreground
                .call("single", QuickJsMethod::Home { filter: false }, token())
                .unwrap(),
            QuickJsOutput::Json(json!([{"nested":[1,true]},2]))
        );
        foreground.unload("single", token()).unwrap();
        assert_eq!(
            foreground.call("single", QuickJsMethod::Home { filter: false }, token()),
            Err(QuickJsError::NotLoaded("single".into()))
        );
        foreground.shutdown();
        assert_eq!(
            foreground.call("single", QuickJsMethod::Home { filter: false }, token()),
            Err(QuickJsError::Shutdown)
        );
    }

    #[test]
    fn worker_context_and_input_admission_limits_are_explicit() {
        assert!(matches!(
            QuickJsPool::for_cores(1, Arc::new(UnsupportedQuickJsHost)),
            Err(QuickJsError::NoWorkers)
        ));
        assert_eq!(pool(128).worker_count(), 3);
        let pool = pool(2);
        for n in 0..MAX_QUICKJS_CONTEXTS_PER_WORKER {
            load(&pool, &n.to_string(), "export default {home(){return 1}};");
        }
        assert!(matches!(
            pool.load(
                "extra",
                QuickJsSource::es_module("main.js", "export default {};"),
                token()
            ),
            Err(QuickJsError::Busy)
        ));
        pool.unload("1", token()).unwrap().wait().unwrap();
        load(&pool, "extra", "export default {home(){return 2}};");
        assert_eq!(
            call(&pool, "extra", QuickJsMethod::Home { filter: false }),
            json!(2)
        );
        assert!(matches!(
            pool.call(
                "0",
                QuickJsMethod::Init {
                    ext: json!("x".repeat(MAX_QUICKJS_JSON_BYTES + 1))
                },
                token()
            ),
            Err(QuickJsError::TooLarge { .. })
        ));
        assert!(matches!(
            pool.load(
                "bad",
                QuickJsSource::es_module("bad.js", "//bbanything"),
                token()
            ),
            Err(QuickJsError::Unsupported(_))
        ));
        assert!(QuickJsMethod::Detail { ids: vec![] }
            .arguments(false, "")
            .is_err());
        assert!(QuickJsMethod::Category {
            tid: "t".into(),
            page: "1".into(),
            filter: false,
            extend: json!([])
        }
        .arguments(false, "")
        .is_err());
        // Accounting includes IDs not passed to Java's detail(first ID).
        let method = QuickJsMethod::Detail {
            ids: vec!["first".into(), "x".repeat(10000)],
        };
        assert!(
            method.retained_input_bytes().unwrap() > method.arguments(false, "").unwrap().len()
        );
    }

    #[test]
    fn unsupported_hosts_missing_imports_and_methods_do_not_fake_success() {
        let pool = pool(2);
        load(
            &pool,
            "unsupported",
            "export default {home(){return req('unsupported')}};",
        );
        let error = pool
            .call(
                "unsupported",
                QuickJsMethod::Home { filter: false },
                token(),
            )
            .unwrap()
            .wait()
            .unwrap_err();
        assert!(
            matches!(error,QuickJsError::JavaScript(message) if message.contains("unsupported host capability: req"))
        );
        load(
            &pool,
            "unsupported",
            "export default {home(){return setTimeout('untrusted code',0)}};",
        );
        assert!(matches!(
            pool.call(
                "unsupported",
                QuickJsMethod::Home { filter: false },
                token()
            )
            .unwrap()
            .wait(),
            Err(QuickJsError::JavaScript(_))
        ));
        load(&pool, "unsupported", "export default {}; ");
        assert_eq!(
            pool.call("unsupported", QuickJsMethod::HomeVod, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::MissingMethod("homeVod".into()))
        );
        let missing =
            QuickJsSource::es_module("main.js", "import './missing.js'; export default {};");
        assert!(pool
            .load("unsupported", missing, token())
            .unwrap()
            .wait()
            .is_err());
    }

    #[test]
    fn promises_are_bounded_and_reset_sibling_contexts() {
        let pool = pool(2);
        load(
            &pool,
            "sibling",
            "export default {home(){return 'still loaded'}};",
        );
        load(
            &pool,
            "pending",
            "export default {home(){return new Promise(()=>{})}};",
        );
        assert_eq!(
            pool.call("pending", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::PendingPromise)
        );
        assert_eq!(
            pool.call("sibling", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::NotLoaded("sibling".into()))
        );
        load(
            &pool,
            "pending",
            r#"export default {home(){return new Promise(()=>{function tick(){Promise.resolve().then(tick)} tick()})}};"#,
        );
        assert_eq!(
            pool.call("pending", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::JobLimit)
        );
        load(
            &pool,
            "pending",
            "export default {async home(){throw new Error('rejected promise')}};",
        );
        assert_eq!(
            pool.call("pending", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::JavaScript("rejected promise".into()))
        );
    }

    struct StartedHost {
        entered: mpsc::SyncSender<()>,
    }
    impl QuickJsHost for StartedHost {
        fn req(
            &self,
            context: &QuickJsHostContext,
            _: &str,
            _: &JsonValue,
        ) -> Result<JsonValue, QuickJsHostError> {
            context.check()?;
            self.entered.send(()).unwrap();
            Ok(JsonValue::Null)
        }
    }
    #[test]
    fn cancellation_interrupts_running_javascript_and_blocks_late_results() {
        let (entered, receive) = mpsc::sync_channel(1);
        let pool = QuickJsPool::for_cores(2, Arc::new(StartedHost { entered })).unwrap();
        load(
            &pool,
            "loop",
            "export default {home(){req('started'); while(true){} }};",
        );
        load(&pool, "sibling", "export default {home(){return 'old'}};");
        let task = pool
            .call("loop", QuickJsMethod::Home { filter: false }, token())
            .unwrap();
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        task.cancel();
        assert_eq!(task.wait(), Err(QuickJsError::Cancelled));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(
            pool.call("sibling", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::NotLoaded("sibling".into()))
        );
        load(
            &pool,
            "loop",
            "export default {home(){return 'new runtime'}};",
        );
        assert_eq!(
            call(&pool, "loop", QuickJsMethod::Home { filter: false }),
            json!("new runtime")
        );
    }

    #[test]
    fn hard_five_second_deadline_interrupts_infinite_loop() {
        let pool = pool(2);
        load(
            &pool,
            "deadline",
            "export default {home(){while(true){} }};",
        );
        let start = Instant::now();
        assert_eq!(
            pool.call("deadline", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::Timeout)
        );
        assert!(start.elapsed() >= Duration::from_secs(4));
        assert!(start.elapsed() < Duration::from_secs(7));
    }

    #[derive(Default)]
    struct ModuleHost {
        text: BTreeMap<String, String>,
        calls: Mutex<Vec<(String, String, String)>>,
    }
    impl QuickJsHost for ModuleHost {
        fn module_source(
            &self,
            context: &QuickJsHostContext,
            canonical: &str,
        ) -> Result<String, QuickJsHostError> {
            context.check()?;
            self.calls.lock().unwrap().push((
                context.source_id.to_string(),
                canonical.into(),
                thread::current().name().unwrap_or("").into(),
            ));
            self.text
                .get(canonical)
                .cloned()
                .ok_or_else(|| QuickJsHostError::Failed("missing test module".into()))
        }
    }

    #[test]
    fn fetched_modules_use_canonical_urls_cache_and_private_source_namespaces() {
        let host = Arc::new(ModuleHost {
            text: BTreeMap::from([
                (
                    "https://modules.invalid/app/net/helper.js".into(),
                    "export {next} from '../../shared.js';".into(),
                ),
                (
                    "https://modules.invalid/shared.js".into(),
                    "let n=0; export const next=()=>++n;".into(),
                ),
                (
                    "https://modules.invalid/late.js".into(),
                    "export const value={nested:[true,3]};".into(),
                ),
            ]),
            ..ModuleHost::default()
        });
        let pool = QuickJsPool::for_cores(2, host.clone()).unwrap();
        for id in ["a", "b"] {
            let mut source = QuickJsSource::es_module(
                "https://modules.invalid/app/main.js",
                r#"
                import {fixed} from './explicit.js'; import {next} from './net/helper.js';
                export default {home(){return [fixed,next()]}};
            "#,
            );
            source.dependencies.insert(
                "https://modules.invalid/app/explicit.js".into(),
                "export const fixed=7;".into(),
            );
            pool.load(id, source, token()).unwrap().wait().unwrap();
        }
        assert_eq!(
            call(&pool, "a", QuickJsMethod::Home { filter: false }),
            json!([7, 1])
        );
        assert_eq!(
            call(&pool, "a", QuickJsMethod::Home { filter: false }),
            json!([7, 2])
        );
        assert_eq!(
            call(&pool, "b", QuickJsMethod::Home { filter: false }),
            json!([7, 1])
        );
        let source = QuickJsSource::es_module(
            "https://modules.invalid/app/main.js",
            "export default {async home(){const {value}=await import('../late.js');return value}};",
        );
        pool.load("dynamic", source, token())
            .unwrap()
            .wait()
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                call(&pool, "dynamic", QuickJsMethod::Home { filter: false }),
                json!({"nested":[true,3]})
            );
        }
        let calls = host.calls.lock().unwrap();
        assert_eq!(calls.len(), 5);
        assert!(calls.iter().all(
            |(_, url, owner)| url.starts_with("https://modules.invalid/")
                && !url.contains("explicit")
                && owner == "tvbox-quickjs-0"
        ));
        assert_eq!(calls.iter().filter(|(id, _, _)| id == "a").count(), 2);
        assert_eq!(calls.iter().filter(|(id, _, _)| id == "b").count(), 2);
        assert_eq!(calls.iter().filter(|(id, _, _)| id == "dynamic").count(), 1);
    }

    #[test]
    fn module_fallback_rejects_local_paths_unsupported_hosts_and_legacy_bytecode() {
        let pool = pool(2);
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import './missing.js'; export default {};",
        );
        let error = pool
            .load("unsupported-module", source, token())
            .unwrap()
            .wait()
            .unwrap_err();
        assert!(error.to_string().contains("module_source"));
        let host = Arc::new(ModuleHost {
            text: BTreeMap::from([(
                "https://modules.invalid/legacy.js".into(),
                "//bbold-bytecode".into(),
            )]),
            ..ModuleHost::default()
        });
        let pool = QuickJsPool::for_cores(2, host.clone()).unwrap();
        let source = QuickJsSource::es_module("main.js", "import './local.js'; export default {};");
        assert!(pool.load("local", source, token()).unwrap().wait().is_err());
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import 'file:///legacy.js'; export default {};",
        );
        assert!(pool.load("file", source, token()).unwrap().wait().is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import './legacy.js'; export default {};",
        );
        let error = pool
            .load("legacy", source, token())
            .unwrap()
            .wait()
            .unwrap_err();
        assert!(error.to_string().contains("legacy QuickJS bytecode"));
        assert_eq!(host.calls.lock().unwrap().len(), 1);
    }

    struct CancelModuleHost;
    impl QuickJsHost for CancelModuleHost {
        fn module_source(
            &self,
            context: &QuickJsHostContext,
            _: &str,
        ) -> Result<String, QuickJsHostError> {
            context.check()?;
            context.cancellation.cancel();
            Ok("export default 'must not execute';".into())
        }
    }
    struct SlowModuleHost;
    impl QuickJsHost for SlowModuleHost {
        fn module_source(
            &self,
            _: &QuickJsHostContext,
            _: &str,
        ) -> Result<String, QuickJsHostError> {
            // Deliberately violate the adapter contract to exercise the runtime's
            // mandatory post-fetch deadline check (not a preemption guarantee).
            thread::sleep(Duration::from_millis(80));
            Ok("export default 'too late';".into())
        }
    }
    #[test]
    fn module_adapter_cancellation_and_post_fetch_deadline_are_checked() {
        let pool = QuickJsPool::for_cores(2, Arc::new(CancelModuleHost)).unwrap();
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import './cancel.js'; export default {};",
        );
        assert_eq!(
            pool.load("cancel-module", source, token()).unwrap().wait(),
            Err(QuickJsError::Cancelled)
        );
        let mut owner = WorkerRuntime::new().unwrap();
        *owner.control.borrow_mut() = Some(QuickJsHostContext::scoped(
            Arc::from("deadline-module"),
            Instant::now() + Duration::from_millis(50),
            token(),
        ));
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import './slow.js'; export default {};",
        );
        assert!(owner
            .load("deadline-module", source, Arc::new(SlowModuleHost))
            .is_err());
        assert_eq!(check_control(&owner.control), Err(QuickJsError::Timeout));
        assert!(!owner.sources.contains_key("deadline-module"));
    }

    #[test]
    fn explicit_and_fetched_module_count_and_text_quotas_are_cumulative() {
        let host = Arc::new(ModuleHost::default());
        let pool = QuickJsPool::for_cores(2, host.clone()).unwrap();
        let mut source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import './extra.js'; export default {};",
        );
        for n in 0..MAX_DEPENDENCIES {
            source.dependencies.insert(
                format!("https://modules.invalid/{n}.js"),
                "export default 1;".into(),
            );
        }
        assert!(pool.load("count", source, token()).unwrap().wait().is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        let large = format!(
            "export default 1;\n//{}",
            "x".repeat(MAX_QUICKJS_MODULE_BYTES - 36)
        );
        let host = Arc::new(ModuleHost {
            text: BTreeMap::from([
                ("https://modules.invalid/a.js".into(), large.clone()),
                ("https://modules.invalid/b.js".into(), large),
                (
                    "https://modules.invalid/too-big.js".into(),
                    "x".repeat(MAX_QUICKJS_MODULE_BYTES + 1),
                ),
            ]),
            ..ModuleHost::default()
        });
        let pool = QuickJsPool::for_cores(2, host.clone()).unwrap();
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import a from './a.js'; import b from './b.js'; export default {home(){return a+b}};",
        );
        let error = pool
            .load("bytes", source, token())
            .unwrap()
            .wait()
            .unwrap_err();
        assert!(error.to_string().contains("size"));
        assert_eq!(host.calls.lock().unwrap().len(), 2);
        let source = QuickJsSource::es_module(
            "https://modules.invalid/main.js",
            "import './too-big.js'; export default {};",
        );
        assert!(pool
            .load("bytes", source, token())
            .unwrap()
            .wait()
            .unwrap_err()
            .to_string()
            .contains("size"));
    }

    #[test]
    fn timeout_and_interval_callbacks_are_async_owner_jobs_with_real_delays_and_args() {
        let pool = pool(2);
        load(
            &pool,
            "timer",
            r#"export default {
            async home(){
                const log=['before']; let callbackThis;
                const cancelled=setTimeout(()=>{throw new Error('cancelled callback ran')},0);
                clearInterval(cancelled);
                const promise=new Promise(resolve=>setTimeout(function(arg){
                    callbackThis=this===globalThis; log.push('timer'); resolve(arg);
                },20,{nested:[1,true]}));
                log.push('after'); Promise.resolve().then(()=>log.push('microtask'));
                const arg=await promise; return {log,arg,callbackThis};
            },
            homeVod(){return new Promise(resolve=>{let n=0;
                const id=setInterval(function(arg){if(++n===3){clearTimeout(id);resolve({n,arg})}},3,'ok');
            });}
        };"#,
        );
        let start = Instant::now();
        assert_eq!(
            call(&pool, "timer", QuickJsMethod::Home { filter: false }),
            json!({
                "log":["before","after","microtask","timer"],"arg":{"nested":[1,true]},"callbackThis":true
            })
        );
        assert!(start.elapsed() >= Duration::from_millis(15));
        assert_eq!(
            call(&pool, "timer", QuickJsMethod::HomeVod),
            json!({"n":3,"arg":"ok"})
        );
    }

    #[test]
    fn timer_queue_args_and_callback_budget_are_bounded() {
        let pool = pool(2);
        load(
            &pool,
            "limits",
            r#"export default {home(){
            const ids=[]; for(let n=0;n<64;n++)ids.push(setTimeout(()=>{},1000));
            let pending=false,args=false,string=false;
            try{setTimeout(()=>{},1000)}catch(e){pending=e.message.includes('timer limit')}
            ids.forEach(clearTimeout);
            try{setTimeout(()=>{},0,...Array(65).fill('x'))}catch(e){args=e.message.includes('exceeds')}
            try{setTimeout('untrusted code',0)}catch(e){string=e.message.includes('function')}
            return {pending,args,string};
        }};"#,
        );
        let start = Instant::now();
        assert_eq!(
            call(&pool, "limits", QuickJsMethod::Home { filter: false }),
            json!({"pending":true,"args":true,"string":true})
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        load(
            &pool,
            "limits",
            r#"export default {home(){return new Promise(()=>{
            function again(){setTimeout(again,0)}again();
        })}};"#,
        );
        assert_eq!(
            pool.call("limits", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::JobLimit)
        );
    }

    #[test]
    fn completed_cancelled_and_unloaded_invocations_cannot_run_late_timers() {
        let mut foreground = QuickJsForeground::new(Arc::new(UnsupportedQuickJsHost)).unwrap();
        foreground
            .load(
                "single",
                QuickJsSource::es_module(
                    "main.js",
                    r#"export default {
            init(){this.late=false;setTimeout(()=>{this.late=true},20)},home(){return this.late}
        };"#,
                ),
                token(),
            )
            .unwrap();
        foreground
            .call(
                "single",
                QuickJsMethod::Init {
                    ext: JsonValue::Null,
                },
                token(),
            )
            .unwrap();
        assert!(foreground.runtime.as_ref().unwrap().sources["single"]
            .timers
            .borrow()
            .entries
            .is_empty());
        thread::sleep(Duration::from_millis(25));
        assert_eq!(
            foreground
                .call("single", QuickJsMethod::Home { filter: false }, token())
                .unwrap(),
            QuickJsOutput::Json(json!(false))
        );
        foreground.unload("single", token()).unwrap();
        let (entered, receive) = mpsc::sync_channel(1);
        let pool = QuickJsPool::for_cores(2, Arc::new(StartedHost { entered })).unwrap();
        load(&pool,"waiting","export default {home(){req('started');return new Promise(resolve=>setTimeout(()=>resolve('late'),1000))}};");
        load(&pool, "sibling", "export default {home(){return 'old'}};");
        let task = pool
            .call("waiting", QuickJsMethod::Home { filter: false }, token())
            .unwrap();
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        task.cancel();
        assert_eq!(task.wait(), Err(QuickJsError::Cancelled));
        assert_eq!(
            pool.call("sibling", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::NotLoaded("sibling".into()))
        );
        load(&pool, "waiting", "export default {home(){return 'new'}};");
        assert_eq!(
            call(&pool, "waiting", QuickJsMethod::Home { filter: false }),
            json!("new")
        );
    }

    #[test]
    fn timer_wait_uses_deadline_and_module_timer_contexts_cannot_cross_sources() {
        let mut owner = WorkerRuntime::new().unwrap();
        let host = Arc::new(UnsupportedQuickJsHost);
        let budget =
            QuickJsHostContext::scoped(Arc::from("a"), Instant::now() + QUICKJS_TIMEOUT, token());
        *owner.control.borrow_mut() = Some(budget);
        owner.load("a",QuickJsSource::es_module("https://modules.invalid/main.js",
            "export default {home(){return new Promise(resolve=>setTimeout(resolve,1000))}};"),host.clone()).unwrap();
        *owner.control.borrow_mut() = Some(QuickJsHostContext::scoped(
            Arc::from("a"),
            Instant::now() + Duration::from_millis(20),
            token(),
        ));
        assert_eq!(
            owner.call("a", &QuickJsMethod::Home { filter: false }),
            Err(QuickJsError::Timeout)
        );
        assert!(owner.sources["a"].timers.borrow().entries.is_empty());
        *owner.control.borrow_mut() = Some(QuickJsHostContext::scoped(
            Arc::from("b"),
            Instant::now() + QUICKJS_TIMEOUT,
            token(),
        ));
        owner
            .load(
                "b",
                QuickJsSource::es_module("https://modules.invalid/main.js", "export default {};"),
                host,
            )
            .unwrap();
        *owner.control.borrow_mut() = Some(QuickJsHostContext::scoped(
            Arc::from("a"),
            Instant::now() + QUICKJS_TIMEOUT,
            token(),
        ));
        let timers = Rc::clone(&owner.sources["a"].timers);
        let _operation = TimerOperation::begin(&timers, &owner.control).unwrap();
        owner.sources["b"].context.with(|ctx| {
            assert!(step_timer(&ctx, &owner.control, &timers, &mut 0).is_err());
            let mut resolver = SourceResolver {
                modules: Rc::clone(&owner.modules),
                control: Rc::clone(&owner.control),
            };
            let base = format!(
                "{}:https://modules.invalid/main.js",
                owner.sources["a"].prefix
            );
            assert!(resolver.resolve(&ctx, &base, "./extra.js", None).is_err());
        });
    }

    #[test]
    fn top_level_module_await_and_factory_promises_can_use_owner_timers() {
        let mut foreground = QuickJsForeground::new(Arc::new(UnsupportedQuickJsHost)).unwrap();
        foreground
            .load(
                "top",
                QuickJsSource::es_module(
                    "main.js",
                    r#"
            await new Promise(resolve=>setTimeout(resolve,5));
            export default async function(){ await new Promise(resolve=>setTimeout(resolve,5));
                return {home(){return 'loaded with timers'}};
            }
        "#,
                ),
                token(),
            )
            .unwrap();
        assert_eq!(
            foreground
                .call("top", QuickJsMethod::Home { filter: false }, token())
                .unwrap(),
            QuickJsOutput::Json(json!("loaded with timers"))
        );
    }

    #[test]
    fn heap_stack_and_output_limits_fail_without_killing_owner_thread() {
        let pool = pool(2);
        load(
            &pool,
            "limits",
            "export default {home(){return new ArrayBuffer(32*1024*1024)}};",
        );
        assert!(pool
            .call("limits", QuickJsMethod::Home { filter: false }, token())
            .unwrap()
            .wait()
            .is_err());
        load(
            &pool,
            "limits",
            "export default {home(){function f(){return 1+f()} return f()}};",
        );
        assert!(matches!(
            pool.call("limits", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::JavaScript(_))
        ));
        load(
            &pool,
            "limits",
            "export default {home(){return 'x'.repeat(1024*1024)}};",
        );
        assert!(matches!(
            pool.call("limits", QuickJsMethod::Home { filter: false }, token())
                .unwrap()
                .wait(),
            Err(QuickJsError::TooLarge { .. })
        ));
        load(&pool, "limits", "export default {home(){return null}};");
        assert_eq!(
            call(&pool, "limits", QuickJsMethod::Home { filter: false }),
            JsonValue::Null
        );
        assert_eq!(
            WorkerRuntime::new()
                .unwrap()
                .runtime
                .memory_usage()
                .malloc_limit as usize,
            QUICKJS_MEMORY_LIMIT
        );
    }
}
