//! Multi-core host CPU pool for parallel parsing, hashing, decoding, and extraction.
//!
//! Designed so TVBox never bottlenecks on a single core when parsing multiple
//! subscriptions, playlists, VOD catalogs, or script payloads. Uses bounded
//! admission and respects [`CancellationToken`] for playback preemption.

use crate::scheduler::CancellationToken;
use crate::topology::{DeviceTopology, MAX_SUPPORTED_THREADS, STACK_SIZE_32BIT, STACK_SIZE_64BIT};
use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

type BoxedJob = Box<dyn FnOnce() + Send + 'static>;

thread_local! {
    static CURRENT_POOL: Cell<*const Shared> = const { Cell::new(std::ptr::null()) };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CpuPoolError {
    QueueFull,
    Cancelled,
    Shutdown,
    /// A task panicked while unwinding was enabled.
    Panicked,
}

impl fmt::Display for CpuPoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull => f.write_str("CPU pool queue is full"),
            Self::Cancelled => f.write_str("CPU task cancelled"),
            Self::Shutdown => f.write_str("CPU pool shut down"),
            Self::Panicked => f.write_str("CPU task panicked"),
        }
    }
}

impl std::error::Error for CpuPoolError {}

type ResultSlot<T> = Arc<(Mutex<Option<Result<T, CpuPoolError>>>, Condvar)>;

struct ResultCompletion<T> {
    slot: ResultSlot<T>,
    completed: bool,
}

impl<T> ResultCompletion<T> {
    fn finish(mut self, result: Result<T, CpuPoolError>) {
        self.completed = true;
        let (lock, ready) = &*self.slot;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
        ready.notify_all();
    }
}

impl<T> Drop for ResultCompletion<T> {
    fn drop(&mut self) {
        if !self.completed {
            let (lock, ready) = &*self.slot;
            *lock.lock().unwrap_or_else(|p| p.into_inner()) = Some(Err(CpuPoolError::Shutdown));
            ready.notify_all();
        }
    }
}

struct BatchCompletion {
    remaining: Arc<(Mutex<usize>, Condvar)>,
}

impl BatchCompletion {
    fn new(remaining: Arc<(Mutex<usize>, Condvar)>) -> Self {
        *remaining.0.lock().unwrap_or_else(|p| p.into_inner()) += 1;
        Self { remaining }
    }
}

impl Drop for BatchCompletion {
    fn drop(&mut self) {
        let (lock, done) = &*self.remaining;
        let mut count = lock.lock().unwrap_or_else(|p| p.into_inner());
        *count -= 1;
        if *count == 0 {
            done.notify_all();
        }
    }
}

fn run_task<T, F>(token: &CancellationToken, work: F) -> Result<T, CpuPoolError>
where
    F: FnOnce(&CancellationToken) -> T,
{
    if token.is_cancelled() {
        return Err(CpuPoolError::Cancelled);
    }
    let _permit = crate::resources::CpuGovernor::global()
        .acquire(
            token,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .map_err(|error| match error {
            crate::resources::AdmissionError::Cancelled => CpuPoolError::Cancelled,
            _ => CpuPoolError::QueueFull,
        })?;
    // This cannot recover in panic=abort builds. In unwind builds, neither a
    // caller nor a worker is left waiting after user code panics.
    let value =
        catch_unwind(AssertUnwindSafe(|| work(token))).map_err(|_| CpuPoolError::Panicked)?;
    if token.is_cancelled() {
        Err(CpuPoolError::Cancelled)
    } else {
        Ok(value)
    }
}

struct PoolState {
    queue: VecDeque<BoxedJob>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<PoolState>,
    available: Condvar,
    capacity: usize,
}

/// A bounded multi-threaded worker pool for CPU-intensive host operations.
pub struct CpuPool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    worker_count: usize,
}

impl CpuPool {
    /// Create a CPU pool auto-sized for the current device (supports 1..=128
    /// logical threads on 64-bit and memory-safe scaling on 32-bit).
    pub fn new(queue_capacity: usize) -> Self {
        Self::from_topology(DeviceTopology::detect(), queue_capacity)
    }

    /// Create a CPU pool from an explicit [`DeviceTopology`].
    pub fn from_topology(topology: DeviceTopology, queue_capacity: usize) -> Self {
        Self::with_workers_and_stack(
            topology.cpu_workers,
            queue_capacity,
            topology.worker_stack_bytes,
        )
    }

    /// Create a CPU pool with an explicit worker count (clamped to `0..=128`)
    /// and queue capacity using architecture-appropriate compact stacks.
    pub fn with_workers(worker_count: usize, queue_capacity: usize) -> Self {
        let stack = if cfg!(target_pointer_width = "64") {
            STACK_SIZE_64BIT
        } else {
            STACK_SIZE_32BIT
        };
        Self::with_workers_and_stack(worker_count, queue_capacity, stack)
    }

    fn with_workers_and_stack(
        worker_count: usize,
        queue_capacity: usize,
        stack_size: usize,
    ) -> Self {
        let worker_count = worker_count.min(MAX_SUPPORTED_THREADS);
        let shared = Arc::new(Shared {
            state: Mutex::new(PoolState {
                queue: VecDeque::with_capacity(queue_capacity),
                shutdown: false,
            }),
            available: Condvar::new(),
            capacity: queue_capacity,
        });
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let worker_shared = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(format!("tvbox-cpu-worker-{index}"))
                .stack_size(stack_size)
                .spawn(move || worker_loop(worker_shared));
            // Thread creation can fail under Android process limits. Keep the
            // pool usable with the workers that did start and fall back to
            // inline execution when none could be created.
            let Ok(handle) = handle else {
                break;
            };
            workers.push(handle);
        }
        let worker_count = workers.len();
        Self {
            shared,
            workers,
            worker_count,
        }
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Execute a single CPU task on the pool and wait for its typed result.
    /// Zero-worker pools and calls from this pool's own workers execute inline.
    /// Panics are returned as [`CpuPoolError::Panicked`] in unwind builds.
    pub fn execute<T, F>(&self, token: &CancellationToken, work: F) -> Result<T, CpuPoolError>
    where
        T: Send + 'static,
        F: FnOnce(&CancellationToken) -> T + Send + 'static,
    {
        if token.is_cancelled() {
            return Err(CpuPoolError::Cancelled);
        }
        if self.worker_count == 0
            || self.is_worker_thread()
            || crate::resources::CpuGovernor::global().held_by_current_thread()
        {
            return run_task(token, work);
        }

        let slot: ResultSlot<T> = Arc::new((Mutex::new(None), Condvar::new()));
        let completion = ResultCompletion {
            slot: Arc::clone(&slot),
            completed: false,
        };
        let worker_token = token.clone();
        let job: BoxedJob = Box::new(move || {
            completion.finish(run_task(&worker_token, work));
        });

        {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.shutdown {
                return Err(CpuPoolError::Shutdown);
            }
            if state.queue.len() >= self.shared.capacity {
                return Err(CpuPoolError::QueueFull);
            }
            state.queue.push_back(job);
        }
        self.shared.available.notify_one();

        let (lock, ready) = &*slot;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        while guard.is_none() {
            if token.is_cancelled() {
                return Err(CpuPoolError::Cancelled);
            }
            let (next, _) = ready
                .wait_timeout(guard, std::time::Duration::from_millis(5))
                .unwrap_or_else(|p| p.into_inner());
            guard = next;
        }
        guard.take().ok_or(CpuPoolError::Shutdown)?
    }

    fn is_worker_thread(&self) -> bool {
        CURRENT_POOL.with(|current| current.get() == Arc::as_ptr(&self.shared))
    }

    /// Map `items` across the pool's workers, preserving input order and
    /// observing `token` between items. External callers never add execution
    /// threads to a nonzero pool. Same-pool nested calls run inline on their
    /// existing worker so saturated pools cannot deadlock on child jobs.
    ///
    /// Existing governor permit holders also execute nested pool calls inline;
    /// otherwise a cross-pool synchronous wait could deadlock the shared budget.
    /// Returns `QueueFull` if no batch can be admitted, and `Panicked` if a
    /// mapper panics in an unwind build. Zero-worker pools execute inline.
    pub fn par_map<I, O, F>(
        &self,
        items: Vec<I>,
        token: &CancellationToken,
        mapper: F,
    ) -> Result<Vec<O>, CpuPoolError>
    where
        I: Send + 'static,
        O: Send + 'static,
        F: Fn(I, &CancellationToken) -> O + Send + Sync + 'static,
    {
        if token.is_cancelled() {
            return Err(CpuPoolError::Cancelled);
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if self.worker_count == 0
            || self.is_worker_thread()
            || crate::resources::CpuGovernor::global().held_by_current_thread()
        {
            let mut results = Vec::with_capacity(items.len());
            for item in items {
                results.push(run_task(token, |t| mapper(item, t))?);
            }
            return Ok(results);
        }

        let total = items.len();
        let indexed: Vec<(usize, I)> = items.into_iter().enumerate().collect();
        let work_queue = Arc::new(Mutex::new(VecDeque::from(indexed)));
        let outputs: Arc<Mutex<Vec<Option<O>>>> =
            Arc::new(Mutex::new((0..total).map(|_| None).collect()));
        let remaining = Arc::new((Mutex::new(0usize), Condvar::new()));
        let failure = Arc::new(Mutex::new(None));
        let mapper = Arc::new(mapper);

        let batch_workers = self.worker_count.min(total);
        let mut dispatched = 0usize;
        for _ in 0..batch_workers {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.shutdown {
                if dispatched == 0 {
                    return Err(CpuPoolError::Shutdown);
                }
                break;
            }
            if state.queue.len() >= self.shared.capacity {
                if dispatched == 0 {
                    return Err(CpuPoolError::QueueFull);
                }
                break;
            }

            let completion = BatchCompletion::new(Arc::clone(&remaining));
            let work_queue = Arc::clone(&work_queue);
            let outputs = Arc::clone(&outputs);
            let failure = Arc::clone(&failure);
            let mapper = Arc::clone(&mapper);
            let worker_token = token.clone();
            let job: BoxedJob = Box::new(move || {
                // Captured before enqueueing, so even dropping a queued job
                // completes its batch. Cancellation must not bypass this guard.
                let _completion = completion;
                loop {
                    if worker_token.is_cancelled()
                        || failure.lock().unwrap_or_else(|p| p.into_inner()).is_some()
                    {
                        break;
                    }
                    let next = {
                        let mut q = work_queue.lock().unwrap_or_else(|p| p.into_inner());
                        q.pop_front()
                    };
                    let Some((idx, item)) = next else {
                        break;
                    };
                    match run_task(&worker_token, |t| mapper(item, t)) {
                        Ok(out) => {
                            let mut guard = outputs.lock().unwrap_or_else(|p| p.into_inner());
                            guard[idx] = Some(out);
                        }
                        Err(error) => {
                            failure
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .get_or_insert(error);
                            break;
                        }
                    }
                }
            });
            state.queue.push_back(job);
            dispatched += 1;
        }
        self.shared.available.notify_all();

        let (lock, done) = &*remaining;
        let mut count = lock.lock().unwrap_or_else(|p| p.into_inner());
        while *count > 0 {
            count = done.wait(count).unwrap_or_else(|p| p.into_inner());
        }
        drop(count);

        if let Some(error) = failure.lock().unwrap_or_else(|p| p.into_inner()).take() {
            return Err(error);
        }
        if token.is_cancelled() {
            return Err(CpuPoolError::Cancelled);
        }

        let mut guard = outputs.lock().unwrap_or_else(|p| p.into_inner());
        let mut results = Vec::with_capacity(total);
        for slot in guard.drain(..) {
            results.push(slot.ok_or(CpuPoolError::Shutdown)?);
        }
        Ok(results)
    }
}

impl Drop for CpuPool {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.shutdown = true;
            state.queue.clear();
        }
        self.shared.available.notify_all();
        let current_thread = thread::current().id();
        for worker in self.workers.drain(..) {
            // A callback may release the pool's last Arc on this worker. Its
            // loop will observe shutdown after the callback; it cannot join itself.
            if worker.thread().id() != current_thread {
                let _ = worker.join();
            }
        }
    }
}

fn worker_loop(shared: Arc<Shared>) {
    CURRENT_POOL.with(|current| current.set(Arc::as_ptr(&shared)));
    loop {
        let pending = {
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(job) = state.queue.pop_front() {
                    break job;
                }
                state = shared
                    .available
                    .wait(state)
                    .unwrap_or_else(|p| p.into_inner());
            }
        };
        // Wrappers must run even for cancelled jobs to publish completion.
        // Keep the worker alive if any other job code panics while unwinding.
        let _ = catch_unwind(AssertUnwindSafe(pending));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    fn start<T, F>(work: F) -> Receiver<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
    }

    fn receive<T>(receiver: &Receiver<T>) -> T {
        receiver
            .recv_timeout(TEST_TIMEOUT)
            .expect("CPU pool test task did not complete before its deadline")
    }

    // Keep the pool inside the timed task: a regression must not hang the test
    // thread while joining deadlocked workers during CpuPool::drop.
    fn within_timeout(work: impl FnOnce() + Send + 'static) {
        receive(&start(work));
    }

    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        ready: Condvar,
    }

    impl Gate {
        fn wait(&self) {
            let guard = self.open.lock().unwrap();
            let (guard, _) = self
                .ready
                .wait_timeout_while(guard, TEST_TIMEOUT, |open| !*open)
                .unwrap();
            assert!(
                *guard,
                "CPU pool test gate was not released before its deadline"
            );
        }

        fn release(&self) {
            *self.open.lock().unwrap() = true;
            self.ready.notify_all();
        }
    }

    fn occupy_workers(pool: &CpuPool) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        let (started, receiver) = mpsc::channel();
        for _ in 0..pool.worker_count() {
            let started = started.clone();
            let gate = Arc::clone(&gate);
            pool.shared
                .state
                .lock()
                .unwrap()
                .queue
                .push_back(Box::new(move || {
                    started.send(()).unwrap();
                    gate.wait();
                }));
            pool.shared.available.notify_all();
            receive(&receiver);
        }
        gate
    }

    fn wait_for_queued(pool: &CpuPool, expected: usize) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        let mut state = pool.shared.state.lock().unwrap();
        while state.queue.len() < expected {
            let timeout = deadline
                .checked_duration_since(Instant::now())
                .expect("expected CPU jobs were not queued before the deadline");
            let (next, _) = pool.shared.available.wait_timeout(state, timeout).unwrap();
            state = next;
        }
    }

    #[test]
    fn par_map_runs_across_multiple_cores_and_preserves_order() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(3, 16));
            let active = Arc::new(AtomicUsize::new(0));
            let max_active = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Gate::default());
            let (started, receiver) = mpsc::channel();
            let p = Arc::clone(&pool);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_active);
            let g = Arc::clone(&gate);
            let mapped_pool = Arc::clone(&pool);
            let result = start(move || {
                p.par_map((0..12).collect(), &CancellationToken::new(), move |x, _| {
                    assert!(
                        mapped_pool.is_worker_thread(),
                        "external caller ran a mapper"
                    );
                    let now = a.fetch_add(1, Ordering::AcqRel) + 1;
                    m.fetch_max(now, Ordering::AcqRel);
                    started.send(()).unwrap();
                    g.wait();
                    a.fetch_sub(1, Ordering::AcqRel);
                    x * x
                })
            });
            for _ in 0..3 {
                receive(&receiver);
            }
            assert_eq!(active.load(Ordering::Acquire), 3);
            gate.release();
            assert_eq!(receive(&result), Ok((0..12).map(|x| x * x).collect()));
            assert_eq!(max_active.load(Ordering::Acquire), 3);
        });
    }

    #[test]
    fn cancelled_queued_batches_complete_without_running_mapper() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(2, 8));
            let gate = occupy_workers(&pool);
            let token = CancellationToken::new();
            let calls = Arc::new(AtomicUsize::new(0));
            let p = Arc::clone(&pool);
            let t = token.clone();
            let c = Arc::clone(&calls);
            let result = start(move || {
                p.par_map(vec![1, 2], &t, move |x, _| {
                    c.fetch_add(1, Ordering::AcqRel);
                    x
                })
            });
            wait_for_queued(&pool, 2);
            token.cancel();
            gate.release();
            assert_eq!(receive(&result), Err(CpuPoolError::Cancelled));
            assert_eq!(calls.load(Ordering::Acquire), 0);
            assert_eq!(pool.execute(&CancellationToken::new(), |_| 42), Ok(42));
        });
    }

    #[test]
    fn par_map_stops_when_cancelled() {
        within_timeout(|| {
            let pool = CpuPool::with_workers(2, 8);
            let token = CancellationToken::new();
            let cancel = token.clone();
            let result = pool.par_map((0..100).collect(), &token, move |x, _| {
                if x == 2 {
                    cancel.cancel();
                }
                x
            });
            assert_eq!(result, Err(CpuPoolError::Cancelled));
        });
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn mapper_panic_completes_batches_and_preserves_workers() {
        within_timeout(|| {
            let pool = CpuPool::with_workers(2, 8);
            assert_eq!(
                pool.par_map(vec![1, 2, 3], &CancellationToken::new(), |_, _| {
                    panic!("mapper panic regression");
                }),
                Err(CpuPoolError::Panicked)
            );
            assert_eq!(
                pool.par_map(vec![1, 2, 3], &CancellationToken::new(), |x, _| x * 2),
                Ok(vec![2, 4, 6])
            );
            assert_eq!(pool.execute(&CancellationToken::new(), |_| 42), Ok(42));
        });
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn execute_panic_is_reported_and_worker_is_reused() {
        within_timeout(|| {
            let pool = CpuPool::with_workers(1, 8);
            assert_eq!(
                pool.execute(&CancellationToken::new(), |_| panic!(
                    "execute panic regression"
                )),
                Err(CpuPoolError::Panicked)
            );
            assert_eq!(pool.execute(&CancellationToken::new(), |_| 42), Ok(42));
        });
    }

    #[test]
    fn nested_calls_on_saturated_pool_complete_inline() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(2, 8));
            let gate = Arc::new(Gate::default());
            let (started, receiver) = mpsc::channel();
            let mut results = Vec::new();
            for offset in 0..2 {
                let p = Arc::clone(&pool);
                let nested = Arc::clone(&pool);
                let gate = Arc::clone(&gate);
                let started = started.clone();
                results.push(start(move || {
                    p.execute(&CancellationToken::new(), move |token| {
                        started.send(()).unwrap();
                        gate.wait();
                        let value = nested.execute(token, move |_| offset * 10)?;
                        let deeper = Arc::clone(&nested);
                        nested.par_map(vec![1, 2, 3], token, move |x, token| {
                            assert!(deeper.is_worker_thread());
                            deeper.execute(token, move |_| value + x).unwrap()
                        })
                    })
                }));
            }
            receive(&receiver);
            receive(&receiver);
            gate.release();
            for (offset, result) in results.iter().enumerate() {
                assert_eq!(
                    receive(result),
                    Ok(Ok(vec![offset * 10 + 1, offset * 10 + 2, offset * 10 + 3]))
                );
            }
        });
    }

    #[test]
    fn single_worker_nested_execute_and_map_complete() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(1, 1));
            let nested = Arc::clone(&pool);
            assert_eq!(
                pool.execute(&CancellationToken::new(), move |token| {
                    let value = nested.execute(token, |_| 10)?;
                    nested.par_map(vec![1, 2], token, move |x, _| value + x)
                }),
                Ok(Ok(vec![11, 12]))
            );
        });
    }

    #[test]
    fn concurrent_execute_and_small_maps_share_worker_limit() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(1, 8));
            let active = Arc::new(AtomicUsize::new(0));
            let max_active = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Gate::default());
            let (started, receiver) = mpsc::channel();
            let p = Arc::clone(&pool);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_active);
            let g = Arc::clone(&gate);
            let executing = start(move || {
                p.execute(&CancellationToken::new(), move |_| {
                    let now = a.fetch_add(1, Ordering::AcqRel) + 1;
                    m.fetch_max(now, Ordering::AcqRel);
                    started.send(()).unwrap();
                    g.wait();
                    a.fetch_sub(1, Ordering::AcqRel);
                    42
                })
            });
            receive(&receiver);
            let mut maps = Vec::new();
            for items in [vec![1], vec![1, 2, 3]] {
                let p = Arc::clone(&pool);
                let mapped_pool = Arc::clone(&pool);
                let a = Arc::clone(&active);
                let m = Arc::clone(&max_active);
                maps.push(start(move || {
                    p.par_map(items, &CancellationToken::new(), move |x, _| {
                        assert!(mapped_pool.is_worker_thread());
                        let now = a.fetch_add(1, Ordering::AcqRel) + 1;
                        m.fetch_max(now, Ordering::AcqRel);
                        a.fetch_sub(1, Ordering::AcqRel);
                        x
                    })
                }));
            }
            wait_for_queued(&pool, 2);
            gate.release();
            assert_eq!(receive(&executing), Ok(42));
            assert_eq!(receive(&maps[0]), Ok(vec![1]));
            assert_eq!(receive(&maps[1]), Ok(vec![1, 2, 3]));
            assert_eq!(max_active.load(Ordering::Acquire), 1);
        });
    }

    #[test]
    fn full_queue_rejects_external_work_without_caller_fallback() {
        within_timeout(|| {
            let pool = CpuPool::with_workers(1, 1);
            let gate = occupy_workers(&pool);
            let (done, receiver) = mpsc::channel();
            pool.shared
                .state
                .lock()
                .unwrap()
                .queue
                .push_back(Box::new(move || {
                    done.send(()).unwrap();
                }));
            let token = CancellationToken::new();
            for items in [vec![1], vec![1, 2]] {
                assert_eq!(
                    pool.par_map(items, &token, |_, _| panic!("queue-full mapper ran")),
                    Err(CpuPoolError::QueueFull)
                );
            }
            assert_eq!(
                pool.execute(&token, |_| panic!("queue-full task ran")),
                Err(CpuPoolError::QueueFull)
            );
            gate.release();
            receive(&receiver);
            assert_eq!(pool.execute(&token, |_| 42), Ok(42));
            let no_queue = CpuPool::with_workers(2, 0);
            assert_eq!(
                no_queue.par_map(vec![1, 2], &token, |x, _| x),
                Err(CpuPoolError::QueueFull)
            );
        });
    }

    #[test]
    fn partially_admitted_batch_drains_all_items() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(3, 1));
            let gate = occupy_workers(&pool);
            let p = Arc::clone(&pool);
            let result = start(move || {
                p.par_map((0..12).collect(), &CancellationToken::new(), |x, _| x * 2)
            });
            wait_for_queued(&pool, 1);
            gate.release();
            assert_eq!(receive(&result), Ok((0..12).map(|x| x * 2).collect()));
        });
    }

    #[test]
    fn dropping_queued_jobs_signals_shutdown() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(2, 8));
            let gate = occupy_workers(&pool);
            let p = Arc::clone(&pool);
            let executing = start(move || p.execute(&CancellationToken::new(), |_| 42));
            wait_for_queued(&pool, 1);
            let p = Arc::clone(&pool);
            let mapping = start(move || p.par_map(vec![1, 2], &CancellationToken::new(), |x, _| x));
            wait_for_queued(&pool, 3);
            // Exercise the same queued-job drop path used by CpuPool::drop
            // without requiring an invalid concurrent drop of a borrowed pool.
            pool.shared.state.lock().unwrap().queue.clear();
            assert_eq!(receive(&executing), Err(CpuPoolError::Shutdown));
            assert_eq!(receive(&mapping), Err(CpuPoolError::Shutdown));
            gate.release();
            assert_eq!(pool.execute(&CancellationToken::new(), |_| 42), Ok(42));
        });
    }

    #[test]
    fn last_pool_owner_can_be_dropped_on_a_worker() {
        within_timeout(|| {
            let pool = Arc::new(CpuPool::with_workers(2, 8));
            let worker_owned_pool = Arc::clone(&pool);
            let gate = Arc::new(Gate::default());
            let worker_gate = Arc::clone(&gate);
            let (started, start_receiver) = mpsc::channel();
            let (done, done_receiver) = mpsc::channel();
            pool.shared
                .state
                .lock()
                .unwrap()
                .queue
                .push_back(Box::new(move || {
                    started.send(()).unwrap();
                    worker_gate.wait();
                    drop(worker_owned_pool);
                    done.send(()).unwrap();
                }));
            pool.shared.available.notify_one();
            receive(&start_receiver);
            drop(pool);
            gate.release();
            receive(&done_receiver);
        });
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn inline_panics_are_reported_consistently() {
        within_timeout(|| {
            let token = CancellationToken::new();
            let pool = CpuPool::with_workers(0, 0);
            assert_eq!(
                pool.execute(&token, |_| panic!("inline execute panic")),
                Err(CpuPoolError::Panicked)
            );
            assert_eq!(
                pool.par_map(vec![1], &token, |_, _| panic!("inline map panic")),
                Err(CpuPoolError::Panicked)
            );
            let pool = Arc::new(CpuPool::with_workers(1, 1));
            let nested = Arc::clone(&pool);
            assert_eq!(
                pool.execute(&token, move |token| nested.par_map(
                    vec![1, 2],
                    token,
                    |_, _| panic!("nested map panic")
                )),
                Ok(Err(CpuPoolError::Panicked))
            );
            assert_eq!(pool.execute(&token, |_| 42), Ok(42));
        });
    }

    #[test]
    fn zero_worker_pool_executes_inline_and_empty_maps_succeed() {
        within_timeout(|| {
            let pool = CpuPool::with_workers(0, 0);
            let token = CancellationToken::new();
            let caller = thread::current().id();
            assert_eq!(
                pool.execute(&token, move |_| thread::current().id()),
                Ok(caller)
            );
            assert_eq!(
                pool.par_map(vec![1, 2], &token, |x, _| x * 2),
                Ok(vec![2, 4])
            );
            assert_eq!(
                pool.par_map(Vec::<usize>::new(), &token, |x, _| x),
                Ok(vec![])
            );
            token.cancel();
            assert_eq!(pool.execute(&token, |_| 42), Err(CpuPoolError::Cancelled));
            assert_eq!(
                pool.par_map(vec![1], &token, |x, _| x),
                Err(CpuPoolError::Cancelled)
            );
            assert_eq!(
                pool.par_map(Vec::<usize>::new(), &token, |x, _| x),
                Err(CpuPoolError::Cancelled)
            );
        });
    }
}
