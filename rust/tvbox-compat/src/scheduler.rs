//! A small, dependency-free scheduler boundary for script-host tasks.
//!
//! The scheduler deliberately does not contain a JavaScript or Python runtime.  A
//! [`Task`] only carries an [`Engine`] marker through its [`Source`] and a
//! [`HostTask`] implementation.  Runtime adapters can be added behind that
//! interface without changing admission, cancellation, or generation handling.

use crate::Engine;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// A monotonically increasing search/playback generation.
pub type Generation = u64;
/// An identifier supplied by the caller for correlating a request and its result.
pub type RequestId = u64;

/// The number of background workers allowed for a number of usable cores.
///
/// One core is reserved for the UI/player. Background worker count is zero on
/// a single-core device; [`Scheduler::submit`] still executes foreground playback
/// tasks synchronously so playback is never made impossible by this reservation.
pub fn worker_count_for_cores(cores: usize) -> usize {
    cores.saturating_sub(1).min(3)
}

/// Alias retained for callers that use the shorter name.
pub fn worker_count(cores: usize) -> usize {
    worker_count_for_cores(cores)
}

/// Engine-specific admission limits layered on top of the fixed worker pool.
///
/// QuickJS runtimes are deliberately capped at `min(cores - 1, 3)` and Python
/// subprocesses at two. `cpu_permits` is shared by every engine so independent
/// host pools cannot collectively oversubscribe the device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SchedulerLimits {
    pub worker_count: usize,
    pub quickjs_workers: usize,
    pub python_workers: usize,
    pub cpu_permits: usize,
}

impl SchedulerLimits {
    pub fn for_cores(cores: usize) -> Self {
        let worker_count = worker_count_for_cores(cores);
        Self {
            worker_count,
            quickjs_workers: worker_count,
            python_workers: worker_count.min(2),
            cpu_permits: worker_count,
        }
    }

    /// Derive scheduler limits from a full [`crate::DeviceTopology`] (supports
    /// up to 128 logical threads on 64-bit while keeping 32-bit lean).
    pub fn from_topology(topology: crate::DeviceTopology) -> Self {
        Self {
            worker_count: topology.compat_workers,
            quickjs_workers: topology.quickjs_workers,
            python_workers: topology.python_workers,
            cpu_permits: topology.compat_workers,
        }
    }

    pub fn new(
        worker_count: usize,
        quickjs_workers: usize,
        python_workers: usize,
        cpu_permits: usize,
    ) -> Self {
        let cpu_permits = if worker_count == 0 {
            0
        } else {
            cpu_permits.max(1).min(worker_count)
        };
        let engine_workers = |requested: usize| {
            if worker_count == 0 {
                0
            } else {
                requested.max(1).min(worker_count)
            }
        };
        Self {
            worker_count,
            quickjs_workers: engine_workers(quickjs_workers.min(3)),
            python_workers: engine_workers(python_workers.min(2)),
            cpu_permits,
        }
    }

    fn engine_limit(self, engine: Engine) -> usize {
        match engine {
            Engine::Jar => self.worker_count,
            Engine::QuickJs => self.quickjs_workers,
            Engine::Python => self.python_workers,
        }
    }
}

/// The source identity and the execution marker for a task.
#[derive(Clone, Debug)]
pub struct Source {
    /// Stable source identity.  Tasks with the same ID never overlap, even if
    /// an adapter supplies a different engine marker.
    pub id: String,
    /// Marker for the future sandbox adapter; this scheduler does not execute an
    /// engine itself.
    pub engine: Engine,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Source {}

impl Hash for Source {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Source {
    /// Create a source using the conservative JAR/default marker.
    pub fn new(id: impl Into<String>) -> Self {
        Self::with_engine(id, Engine::Jar)
    }

    /// Create a source with an explicit future runtime marker.
    pub fn with_engine(id: impl Into<String>, engine: Engine) -> Self {
        Self {
            id: id.into(),
            engine,
        }
    }

    /// Return the stable source identity.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Return the runtime marker.
    pub const fn engine(&self) -> Engine {
        self.engine
    }
}

/// A caller-visible request identity and source pair.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Request {
    pub id: RequestId,
    pub source: Source,
}

impl Request {
    pub fn new(id: RequestId, source: Source) -> Self {
        Self { id, source }
    }

    pub fn id(&self) -> RequestId {
        self.id
    }

    pub fn source(&self) -> &Source {
        &self.source
    }
}

/// Scheduling priority.
///
/// `Playback` is intentionally available as an escape hatch for a foreground
/// adapter.  Background admission and cancellation during playback apply only
/// to [`Priority::Background`].
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Priority {
    Background = 0,
    Playback = 1,
}

impl Priority {
    pub const FOREGROUND: Self = Self::Playback;

    pub const fn is_background(self) -> bool {
        matches!(self, Self::Background)
    }
}

/// Errors a host closure can report without pretending to be an engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskError {
    Failed(String),
    Cancelled,
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(message) => f.write_str(message),
            Self::Cancelled => f.write_str("host task cancelled"),
        }
    }
}

impl std::error::Error for TaskError {}

/// Result returned by a [`HostTask`] implementation.
pub type HostResult = Result<(), TaskError>;

/// Converts a closure's return value into the scheduler's host result.
///
/// The unit implementation keeps the common `move |_| { ... }` closure shape
/// ergonomic, while `HostResult` lets an adapter report a structured failure.
pub trait HostOutcome {
    fn into_host_result(self) -> HostResult;
}

impl HostOutcome for () {
    fn into_host_result(self) -> HostResult {
        Ok(())
    }
}

impl HostOutcome for HostResult {
    fn into_host_result(self) -> HostResult {
        self
    }
}

/// The execution boundary for a future QuickJS/Python/etc. adapter.
///
/// The closure is run on exactly one scheduler worker.  It must observe the
/// token while waiting or doing bounded work; the scheduler also suppresses its
/// result if cancellation or a generation change wins the race.
pub trait HostTask: Send + 'static {
    fn execute(self: Box<Self>, cancellation: CancellationToken) -> HostResult;

    fn run(self: Box<Self>, cancellation: CancellationToken) -> HostResult {
        self.execute(cancellation)
    }
}

impl<F, R> HostTask for F
where
    F: FnOnce(CancellationToken) -> R + Send + 'static,
    R: HostOutcome,
{
    fn execute(self: Box<Self>, cancellation: CancellationToken) -> HostResult {
        (*self)(cancellation).into_host_result()
    }
}

/// A task submitted to the bounded scheduler.
pub struct Task {
    pub request: Request,
    pub generation: Generation,
    pub priority: Priority,
    host_task: Box<dyn HostTask>,
}

impl Task {
    pub fn new<H>(
        request: Request,
        generation: Generation,
        priority: Priority,
        host_task: H,
    ) -> Self
    where
        H: HostTask,
    {
        Self {
            request,
            generation,
            priority,
            host_task: Box::new(host_task),
        }
    }

    /// Build a task from a closure returning a [`HostResult`].
    pub fn from_fn<F, R>(
        request: Request,
        generation: Generation,
        priority: Priority,
        host_task: F,
    ) -> Self
    where
        F: FnOnce(CancellationToken) -> R + Send + 'static,
        R: HostOutcome,
    {
        Self::new(request, generation, priority, host_task)
    }

    /// Build a task from an action whose successful completion has no value.
    pub fn from_action<F>(
        request: Request,
        generation: Generation,
        priority: Priority,
        action: F,
    ) -> Self
    where
        F: FnOnce(CancellationToken) + Send + 'static,
    {
        Self::new(request, generation, priority, move |token| {
            action(token);
        })
    }

    pub fn source(&self) -> &Source {
        &self.request.source
    }

    pub fn request_id(&self) -> RequestId {
        self.request.id
    }

    pub const fn engine(&self) -> Engine {
        self.request.source.engine
    }
}

/// A cancellation token that can be cloned into a host task.
///
/// Child tokens share the parent's notification signal.  This means a host
/// waiting in `wait_cancelled` is woken by a scheduler-wide playback
/// preemption, while a caller can still cancel one task independently.
#[derive(Clone)]
pub struct CancellationToken {
    state: Arc<CancellationState>,
}

struct CancellationState {
    cancelled: AtomicBool,
    observer: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    parent: Option<Arc<CancellationState>>,
    signal: Arc<(Mutex<()>, Condvar)>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            state: Arc::new(CancellationState {
                cancelled: AtomicBool::new(false),
                observer: None,
                parent: None,
                signal: Arc::new((Mutex::new(()), Condvar::new())),
            }),
        }
    }

    /// External cancellation is observed without a watcher thread. The callback
    /// must not block/panic or recursively inspect this same token.
    pub fn with_observer(observer: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            state: Arc::new(CancellationState {
                cancelled: AtomicBool::new(false),
                observer: Some(Box::new(observer)),
                parent: None,
                signal: Arc::new((Mutex::new(()), Condvar::new())),
            }),
        }
    }

    fn child(&self) -> Self {
        Self {
            state: Arc::new(CancellationState {
                cancelled: AtomicBool::new(false),
                observer: None,
                parent: Some(Arc::clone(&self.state)),
                signal: Arc::clone(&self.state.signal),
            }),
        }
    }

    /// Create a child token which is cancelled when this token is cancelled.
    pub fn child_token(&self) -> Self {
        self.child()
    }

    pub fn cancel(&self) {
        let _guard = self
            .state
            .signal
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.state.cancelled.store(true, Ordering::Release);
        self.state.signal.1.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::Acquire)
            || self
                .state
                .observer
                .as_ref()
                .is_some_and(|observe| observe())
            || self
                .state
                .parent
                .as_ref()
                .is_some_and(|parent| parent_cancelled(parent))
    }

    /// Block until this token or one of its parents is cancelled.
    pub fn wait_cancelled(&self) {
        let (lock, signal) = &*self.state.signal;
        let mut guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        while !self.is_cancelled() {
            guard = signal
                .wait_timeout(guard, Duration::from_millis(10))
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
    }

    /// Wait for cancellation, returning `false` when the timeout expires.
    pub fn wait_cancelled_timeout(&self, timeout: Duration) -> bool {
        let (lock, signal) = &*self.state.signal;
        let mut guard = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let start = std::time::Instant::now();
        loop {
            if self.is_cancelled() {
                return true;
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return false;
            }
            guard = signal
                .wait_timeout(guard, remaining.min(Duration::from_millis(10)))
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
    }
}

fn parent_cancelled(parent: &CancellationState) -> bool {
    parent.cancelled.load(Ordering::Acquire)
        || parent.observer.as_ref().is_some_and(|observe| observe())
        || parent
            .parent
            .as_ref()
            .is_some_and(|ancestor| parent_cancelled(ancestor))
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Admission and execution errors returned by the scheduler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SchedulerError {
    /// The bounded queue (or a zero-worker device) cannot accept this task.
    Busy,
    /// The task was cancelled by its caller or by playback preemption.
    Cancelled,
    /// The task's generation is no longer current.
    Stale,
    /// The scheduler is being shut down.
    Shutdown,
    /// The host boundary returned an error.
    Host(TaskError),
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("scheduler busy"),
            Self::Cancelled => f.write_str("task cancelled"),
            Self::Stale => f.write_str("stale task generation"),
            Self::Shutdown => f.write_str("scheduler shut down"),
            Self::Host(error) => write!(f, "host task failed: {error}"),
        }
    }
}

impl std::error::Error for SchedulerError {}

struct Completion {
    result: Mutex<Option<Result<(), SchedulerError>>>,
    ready: Condvar,
}

impl Completion {
    fn new() -> Self {
        Self {
            result: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn complete(&self, result: Result<(), SchedulerError>) -> bool {
        let mut slot = self
            .result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if slot.is_some() {
            return false;
        }
        *slot = Some(result);
        self.ready.notify_all();
        true
    }

    fn wait(&self) -> Result<(), SchedulerError> {
        let mut slot = self
            .result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        while slot.is_none() {
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        slot.clone().unwrap_or(Err(SchedulerError::Shutdown))
    }

    fn wait_timeout(&self, timeout: Duration) -> Option<Result<(), SchedulerError>> {
        let slot = self
            .result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (slot, _) = self
            .ready
            .wait_timeout_while(slot, timeout, |result| result.is_none())
            .unwrap_or_else(|poison| poison.into_inner());
        slot.clone()
    }

    fn try_wait(&self) -> Option<Result<(), SchedulerError>> {
        self.result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

/// A submitted task's cancellation and completion handle.
#[derive(Clone)]
pub struct TaskHandle {
    token: CancellationToken,
    completion: Arc<Completion>,
    wake: Arc<Condvar>,
}

impl TaskHandle {
    /// Cancel this task.  Completion is published immediately, even when a
    /// host closure is temporarily ignoring its token; a late host return can
    /// never replace this result.
    pub fn cancel(&self) -> bool {
        self.token.cancel();
        self.wake.notify_all();
        self.completion.complete(Err(SchedulerError::Cancelled))
    }

    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    pub fn wait(&self) -> Result<(), SchedulerError> {
        self.completion.wait()
    }

    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<(), SchedulerError>> {
        self.completion.wait_timeout(timeout)
    }

    pub fn try_wait(&self) -> Option<Result<(), SchedulerError>> {
        self.completion.try_wait()
    }
}

struct PendingTask {
    id: u64,
    task: Task,
    token: CancellationToken,
    completion: Arc<Completion>,
}

struct ActiveTask {
    priority: Priority,
    engine: Engine,
    token: CancellationToken,
    completion: Arc<Completion>,
}

struct State {
    queue: VecDeque<PendingTask>,
    active: HashMap<u64, ActiveTask>,
    active_sources: HashSet<Source>,
    active_by_engine: [usize; 3],
    active_cpu: usize,
    limits: SchedulerLimits,
    next_id: u64,
    generation: Generation,
    accepting_background: bool,
    shutdown: bool,
    root_token: CancellationToken,
}

struct Shared {
    state: Mutex<State>,
    available: Arc<Condvar>,
}

/// A fixed-worker, bounded scheduler for background host tasks.
pub struct Scheduler {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    queue_capacity: usize,
    worker_count: usize,
    limits: SchedulerLimits,
}

impl Scheduler {
    /// Construct a scheduler using the process' available parallelism.
    pub fn new(queue_capacity: usize) -> Self {
        let cores = thread::available_parallelism()
            .map(|parallelism| parallelism.get())
            .unwrap_or(1);
        Self::new_with_cores(cores, queue_capacity)
    }

    /// Construct a scheduler with an injected core count.  This is also useful
    /// for deterministic tests and devices whose usable quota is supplied by a
    /// host application.
    pub fn new_with_cores(cores: usize, queue_capacity: usize) -> Self {
        Self::new_with_limits(SchedulerLimits::for_cores(cores), queue_capacity)
    }

    /// Construct a scheduler from a [`crate::DeviceTopology`], scaling cleanly
    /// up to 128 logical threads with compact per-thread stacks.
    pub fn from_topology(topology: crate::DeviceTopology, queue_capacity: usize) -> Self {
        let limits = SchedulerLimits::from_topology(topology);
        Self::build_with_limits(limits, queue_capacity, topology.worker_stack_bytes)
    }

    /// Construct a scheduler with explicit per-engine and shared CPU limits.
    pub fn new_with_limits(limits: SchedulerLimits, queue_capacity: usize) -> Self {
        let limits = SchedulerLimits::new(
            limits.worker_count.min(crate::MAX_SUPPORTED_THREADS),
            limits.quickjs_workers,
            limits.python_workers,
            limits.cpu_permits,
        );
        let stack = if cfg!(target_pointer_width = "64") {
            crate::STACK_SIZE_64BIT
        } else {
            crate::STACK_SIZE_32BIT
        };
        Self::build_with_limits(limits, queue_capacity, stack)
    }

    fn build_with_limits(
        limits: SchedulerLimits,
        queue_capacity: usize,
        stack_size: usize,
    ) -> Self {
        let worker_count = limits.worker_count.min(crate::MAX_SUPPORTED_THREADS);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                active: HashMap::new(),
                active_sources: HashSet::new(),
                active_by_engine: [0; 3],
                active_cpu: 0,
                limits,
                next_id: 0,
                generation: 1,
                accepting_background: true,
                shutdown: false,
                root_token: CancellationToken::new(),
            }),
            available: Arc::new(Condvar::new()),
        });
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let worker_shared = Arc::clone(&shared);
            let worker = thread::Builder::new()
                .name(format!("tvbox-compat-worker-{index}"))
                .stack_size(stack_size)
                .spawn(move || worker_loop(worker_shared));
            // Android may refuse a thread under process limits. Continue with
            // the workers that did start and let foreground work run inline
            // when no worker is available instead of panicking during startup.
            let Ok(worker) = worker else {
                break;
            };
            workers.push(worker);
        }
        let worker_count = workers.len();
        let limits = SchedulerLimits::new(
            worker_count,
            limits.quickjs_workers,
            limits.python_workers,
            limits.cpu_permits,
        );
        shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .limits = limits;
        Self {
            shared,
            workers,
            queue_capacity,
            worker_count,
            limits,
        }
    }

    pub fn with_cores(cores: usize, queue_capacity: usize) -> Self {
        Self::new_with_cores(cores, queue_capacity)
    }

    pub fn limits(&self) -> SchedulerLimits {
        self.limits
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    pub const fn capacity(&self) -> usize {
        self.queue_capacity
    }

    pub fn generation(&self) -> Generation {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .generation
    }

    pub fn is_accepting_background(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .accepting_background
    }

    pub fn queued_len(&self) -> usize {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .queue
            .len()
    }

    pub fn active_len(&self) -> usize {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .active
            .len()
    }

    pub fn active_for_engine(&self, engine: Engine) -> usize {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .active_by_engine[engine_slot(engine)]
    }

    pub fn active_cpu(&self) -> usize {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .active_cpu
    }

    /// The current scheduler-wide cancellation token.  It is mostly useful to
    /// a host adapter that also has bounded work outside a single [`Task`].
    pub fn cancellation_token(&self) -> CancellationToken {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .root_token
            .clone()
    }

    /// Try to enqueue a task without waiting for capacity.
    pub fn submit(&self, task: Task) -> Result<TaskHandle, SchedulerError> {
        let completion = Arc::new(Completion::new());
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if task.generation != state.generation {
            return Err(SchedulerError::Stale);
        }
        if state.shutdown {
            return Err(SchedulerError::Shutdown);
        }
        if task.priority.is_background() && !state.accepting_background {
            return Err(SchedulerError::Busy);
        }
        prune_cancelled(&mut state);
        let inline_foreground = self.worker_count == 0 && !task.priority.is_background();
        if inline_foreground {
            let token = CancellationToken::new();
            drop(state);
            let outcome = if token.is_cancelled() {
                Err(SchedulerError::Cancelled)
            } else {
                task.host_task
                    .run(token.clone())
                    .map_err(SchedulerError::Host)
            };
            completion.complete(outcome);
            return Ok(TaskHandle {
                token,
                completion,
                wake: Arc::clone(&self.shared.available),
            });
        }
        if self.worker_count == 0
            || self.queue_capacity == 0
            || state.queue.len() >= self.queue_capacity
        {
            return Err(SchedulerError::Busy);
        }

        let token = if task.priority.is_background() {
            state.root_token.child()
        } else {
            CancellationToken::new()
        };
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1);
        state.queue.push_back(PendingTask {
            id,
            task,
            token: token.clone(),
            completion: Arc::clone(&completion),
        });
        drop(state);
        self.shared.available.notify_one();
        Ok(TaskHandle {
            token,
            completion,
            wake: Arc::clone(&self.shared.available),
        })
    }

    pub fn submit_task(&self, task: Task) -> Result<TaskHandle, SchedulerError> {
        self.submit(task)
    }

    /// Close background admission, advance the generation, and cancel all
    /// queued/running background work.  A stale playback signal cannot reopen a
    /// newer generation: callers must use the current generation in
    /// [`Self::resume_background`].
    pub fn preempt_for_playback(&self, generation: Generation) -> Result<(), SchedulerError> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if generation < state.generation {
            return Err(SchedulerError::Stale);
        }
        state.generation = generation;
        state.accepting_background = false;
        state.root_token.cancel();

        let mut retained = VecDeque::with_capacity(state.queue.len());
        while let Some(pending) = state.queue.pop_front() {
            if pending.task.priority.is_background() {
                pending.token.cancel();
                pending.completion.complete(Err(SchedulerError::Cancelled));
            } else {
                retained.push_back(pending);
            }
        }
        state.queue = retained;
        for active in state.active.values() {
            if active.priority.is_background() {
                active.token.cancel();
                active.completion.complete(Err(SchedulerError::Cancelled));
            }
        }
        drop(state);
        self.shared.available.notify_all();
        Ok(())
    }

    pub fn preempt(&self, generation: Generation) -> Result<(), SchedulerError> {
        self.preempt_for_playback(generation)
    }

    /// Reopen background admission for exactly the current generation.
    pub fn resume_background(&self, generation: Generation) -> Result<(), SchedulerError> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if generation != state.generation {
            return Err(SchedulerError::Stale);
        }
        if state.shutdown {
            return Err(SchedulerError::Shutdown);
        }
        state.root_token = CancellationToken::new();
        state.accepting_background = true;
        drop(state);
        self.shared.available.notify_all();
        Ok(())
    }

    pub fn resume(&self, generation: Generation) -> Result<(), SchedulerError> {
        self.resume_background(generation)
    }

    pub fn end_playback(&self, generation: Generation) -> Result<(), SchedulerError> {
        self.resume_background(generation)
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.shutdown = true;
        state.accepting_background = false;
        state.root_token.cancel();
        while let Some(pending) = state.queue.pop_front() {
            pending.token.cancel();
            pending.completion.complete(Err(SchedulerError::Shutdown));
        }
        for active in state.active.values() {
            active.token.cancel();
            active.completion.complete(Err(SchedulerError::Shutdown));
        }
        drop(state);
        self.shared.available.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn prune_cancelled(state: &mut State) {
    while let Some(index) = state
        .queue
        .iter()
        .position(|pending| pending.token.is_cancelled())
    {
        if let Some(pending) = state.queue.remove(index) {
            pending.completion.complete(Err(SchedulerError::Cancelled));
        }
    }
}

fn engine_slot(engine: Engine) -> usize {
    match engine {
        Engine::Jar => 0,
        Engine::QuickJs => 1,
        Engine::Python => 2,
    }
}

fn take_runnable(state: &mut State) -> Option<PendingTask> {
    prune_cancelled(state);

    let mut selected = None;
    for (index, pending) in state.queue.iter().enumerate() {
        if state.active_sources.contains(&pending.task.request.source) {
            continue;
        }
        let engine = pending.task.engine();
        let engine_slot = engine_slot(engine);
        if state.active_by_engine[engine_slot] >= state.limits.engine_limit(engine)
            || state.active_cpu >= state.limits.cpu_permits
        {
            continue;
        }
        if selected
            .map(|selected_index| pending.task.priority > state.queue[selected_index].task.priority)
            .unwrap_or(true)
        {
            selected = Some(index);
        }
    }
    let index = selected?;
    let pending = state.queue.remove(index)?;
    let engine = pending.task.engine();
    state
        .active_sources
        .insert(pending.task.request.source.clone());
    state.active_by_engine[engine_slot(engine)] += 1;
    state.active_cpu += 1;
    state.active.insert(
        pending.id,
        ActiveTask {
            priority: pending.task.priority,
            engine,
            token: pending.token.clone(),
            completion: Arc::clone(&pending.completion),
        },
    );
    Some(pending)
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        let pending = {
            let mut state = shared
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(pending) = take_runnable(&mut state) {
                    break pending;
                }
                state = shared
                    .available
                    .wait(state)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
        };

        let outcome = if pending.token.is_cancelled() {
            Err(SchedulerError::Cancelled)
        } else {
            pending
                .task
                .host_task
                .run(pending.token.clone())
                .map_err(SchedulerError::Host)
        };

        let mut state = shared
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let final_result = if pending.token.is_cancelled() {
            Err(SchedulerError::Cancelled)
        } else if pending.task.priority.is_background()
            && pending.task.generation != state.generation
        {
            Err(SchedulerError::Stale)
        } else {
            outcome
        };
        state.active_sources.remove(&pending.task.request.source);
        if let Some(active) = state.active.remove(&pending.id) {
            state.active_by_engine[engine_slot(active.engine)] =
                state.active_by_engine[engine_slot(active.engine)].saturating_sub(1);
            state.active_cpu = state.active_cpu.saturating_sub(1);
        }
        pending.completion.complete(final_result);
        drop(state);
        shared.available.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn request(id: RequestId, source: &str) -> Request {
        Request::new(id, Source::with_engine(source, Engine::QuickJs))
    }

    fn successful_task(id: RequestId, source: &str, generation: Generation) -> Task {
        Task::from_action(
            request(id, source),
            generation,
            Priority::Background,
            |_| {},
        )
    }

    #[test]
    fn worker_limit_reserves_one_core_and_caps_at_three() {
        assert_eq!(worker_count_for_cores(1), 0);
        assert_eq!(worker_count_for_cores(2), 1);
        assert_eq!(worker_count_for_cores(3), 2);
        assert_eq!(worker_count_for_cores(4), 3);
        assert_eq!(worker_count_for_cores(8), 3);
        assert_eq!(
            SchedulerLimits::new(8, 99, 99, 99),
            SchedulerLimits {
                worker_count: 8,
                quickjs_workers: 3,
                python_workers: 2,
                cpu_permits: 8,
            }
        );
    }

    #[test]
    fn engine_and_shared_cpu_limits_bound_parallel_host_work() {
        let scheduler = Scheduler::new_with_limits(SchedulerLimits::new(3, 1, 2, 2), 16);
        let quickjs_active = Arc::new(AtomicUsize::new(0));
        let quickjs_maximum = Arc::new(AtomicUsize::new(0));
        let mut quickjs_handles = Vec::new();
        for id in 0..3 {
            let active = Arc::clone(&quickjs_active);
            let maximum = Arc::clone(&quickjs_maximum);
            quickjs_handles.push(
                scheduler
                    .submit(Task::from_action(
                        request(id, &format!("quickjs-{id}")),
                        1,
                        Priority::Background,
                        move |_| {
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            maximum.fetch_max(now, Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(5));
                            active.fetch_sub(1, Ordering::SeqCst);
                        },
                    ))
                    .unwrap(),
            );
        }
        for handle in quickjs_handles {
            assert_eq!(handle.wait(), Ok(()));
        }
        assert_eq!(quickjs_maximum.load(Ordering::SeqCst), 1);

        let shared_active = Arc::new(AtomicUsize::new(0));
        let shared_maximum = Arc::new(AtomicUsize::new(0));
        let mut mixed_handles = Vec::new();
        for (id, engine) in [
            (10, Engine::QuickJs),
            (11, Engine::QuickJs),
            (12, Engine::Python),
        ] {
            let active = Arc::clone(&shared_active);
            let maximum = Arc::clone(&shared_maximum);
            mixed_handles.push(
                scheduler
                    .submit(Task::from_action(
                        Request::new(id, Source::with_engine(format!("mixed-{id}"), engine)),
                        1,
                        Priority::Background,
                        move |_| {
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            maximum.fetch_max(now, Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(5));
                            active.fetch_sub(1, Ordering::SeqCst);
                        },
                    ))
                    .unwrap(),
            );
        }
        for handle in mixed_handles {
            assert_eq!(handle.wait(), Ok(()));
        }
        assert!(shared_maximum.load(Ordering::SeqCst) <= 2);
    }

    #[test]
    fn single_core_runs_foreground_inline_but_rejects_background() {
        let scheduler = Scheduler::new_with_cores(1, 0);
        let invoked = Arc::new(AtomicBool::new(false));
        let task_invoked = Arc::clone(&invoked);
        let playback = scheduler
            .submit(Task::from_action(
                request(1, "foreground"),
                1,
                Priority::Playback,
                move |_| {
                    task_invoked.store(true, Ordering::Release);
                },
            ))
            .expect("foreground playback must remain available on one core");
        assert_eq!(playback.wait(), Ok(()));
        assert!(invoked.load(Ordering::Acquire));
        assert!(matches!(
            scheduler.submit(successful_task(2, "background", 1)),
            Err(SchedulerError::Busy)
        ));
    }

    #[test]
    fn same_source_tasks_never_overlap() {
        let scheduler = Scheduler::new_with_cores(4, 8);
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for id in 0..6 {
            let active = Arc::clone(&active);
            let maximum = Arc::clone(&maximum);
            handles.push(
                scheduler
                    .submit(Task::from_action(
                        request(id, "same-source"),
                        1,
                        Priority::Background,
                        move |_| {
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            maximum.fetch_max(now, Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(3));
                            active.fetch_sub(1, Ordering::SeqCst);
                        },
                    ))
                    .expect("same-source task should be admitted"),
            );
        }
        for handle in handles {
            assert_eq!(handle.wait(), Ok(()));
        }
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn different_sources_run_in_parallel() {
        let scheduler = Scheduler::new_with_cores(3, 4);
        let barrier = Arc::new(Barrier::new(3));
        let first_barrier = Arc::clone(&barrier);
        let second_barrier = Arc::clone(&barrier);
        let first = scheduler
            .submit(Task::from_action(
                request(1, "source-a"),
                1,
                Priority::Background,
                move |_| {
                    first_barrier.wait();
                },
            ))
            .expect("first source should be admitted");
        let second = scheduler
            .submit(Task::from_action(
                request(2, "source-b"),
                1,
                Priority::Background,
                move |_| {
                    second_barrier.wait();
                },
            ))
            .expect("second source should be admitted");
        barrier.wait();
        assert_eq!(first.wait(), Ok(()));
        assert_eq!(second.wait(), Ok(()));
    }

    #[test]
    fn queue_is_bounded_without_waiting() {
        let scheduler = Scheduler::new_with_cores(2, 1);
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(AtomicBool::new(false));
        let task_release = Arc::clone(&release);
        let task_started = Arc::clone(&started);
        let first = scheduler
            .submit(Task::from_action(
                request(1, "running"),
                1,
                Priority::Background,
                move |_| {
                    task_started.wait();
                    while !task_release.load(Ordering::Acquire) {
                        thread::yield_now();
                    }
                },
            ))
            .expect("first task should be admitted");
        started.wait();
        let second = scheduler
            .submit(successful_task(2, "queued", 1))
            .expect("one queued task should fit");
        assert!(matches!(
            scheduler.submit(successful_task(3, "full", 1)),
            Err(SchedulerError::Busy)
        ));
        release.store(true, Ordering::Release);
        assert_eq!(first.wait(), Ok(()));
        assert_eq!(second.wait(), Ok(()));
    }

    #[test]
    fn playback_preemption_has_no_late_success_result() {
        let scheduler = Scheduler::new_with_cores(2, 4);
        let started = Arc::new(Barrier::new(2));
        let task_started = Arc::clone(&started);
        let running = scheduler
            .submit(Task::from_action(
                request(1, "slow-source"),
                1,
                Priority::Background,
                move |token| {
                    task_started.wait();
                    while !token.is_cancelled() {
                        thread::yield_now();
                    }
                    thread::sleep(Duration::from_millis(10));
                },
            ))
            .expect("running task should be admitted");
        started.wait();
        let queued = scheduler
            .submit(successful_task(2, "queued-source", 1))
            .expect("queued task should be admitted");
        scheduler.preempt_for_playback(2).unwrap();
        assert_eq!(running.wait(), Err(SchedulerError::Cancelled));
        assert_eq!(queued.wait(), Err(SchedulerError::Cancelled));
        assert!(matches!(
            scheduler.submit(successful_task(2, "new-source", 2)),
            Err(SchedulerError::Busy)
        ));
        assert!(matches!(
            scheduler.submit(successful_task(3, "old-source", 1)),
            Err(SchedulerError::Stale)
        ));
    }

    #[test]
    fn only_the_new_generation_reopens_background_admission() {
        let scheduler = Scheduler::new_with_cores(2, 2);
        scheduler.preempt_for_playback(2).unwrap();
        assert_eq!(scheduler.resume_background(1), Err(SchedulerError::Stale));
        assert!(!scheduler.is_accepting_background());
        scheduler.resume_background(2).unwrap();
        let task = scheduler
            .submit(successful_task(1, "fresh-source", 2))
            .expect("new generation should run after resume");
        assert_eq!(task.wait(), Ok(()));
    }

    #[test]
    fn cancellation_token_is_observable_and_propagates_to_children() {
        let parent = CancellationToken::new();
        let child = parent.child();
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
    }
}
