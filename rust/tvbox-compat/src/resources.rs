//! Shared CPU admission for Rust host operations across otherwise independent
//! engine/network/UI pools. Limits derive from usable logical cores, not runtime
//! count. Nested synchronous host calls on the same thread reuse one permit.

use crate::CancellationToken;
use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// JavaScript helper modules shipped by the legacy TVBox client.
///
/// A large number of existing sources import these modules with a relative
/// `lib/...` path.  Keeping them in the Rust compatibility crate lets the
/// QuickJS loader resolve those imports without a Java asset manager or an
/// unbounded filesystem search.  The caller still applies the normal source
/// and memory quotas before evaluating the returned text.
pub fn bundled_js_module(canonical_url: &str) -> Option<&'static str> {
    let path = canonical_url
        .split('?')
        .next()
        .unwrap_or(canonical_url)
        .split('#')
        .next()
        .unwrap_or(canonical_url);
    let name = path.rsplit('/').next()?;
    match name {
        "cat.js" => Some(include_str!("../assets/js/lib/cat.js")),
        "cheerio.min.js" => Some(include_str!("../assets/js/lib/cheerio.min.js")),
        "crypto-js.js" => Some(include_str!("../assets/js/lib/crypto-js.js")),
        "gbk.js" => Some(include_str!("../assets/js/lib/gbk.js")),
        "net.js" => Some(include_str!("../assets/js/lib/net.js")),
        "similarity.js" => Some(include_str!("../assets/js/lib/similarity.js")),
        "utils.js" => Some(include_str!("../assets/js/lib/utils.js")),
        "模板.js" => Some(include_str!("../assets/js/lib/模板.js")),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionError {
    Cancelled,
    Timeout,
    Busy,
}
struct State {
    active: usize,
    peak: usize,
}
struct Shared {
    limit: usize,
    state: Mutex<State>,
    changed: Condvar,
}
#[derive(Clone)]
pub struct CpuGovernor(Arc<Shared>);
thread_local! { static HELD: RefCell<HashMap<usize,usize>> = RefCell::new(HashMap::new()); }
static GLOBAL: OnceLock<CpuGovernor> = OnceLock::new();
impl CpuGovernor {
    pub fn new(limit: usize) -> Self {
        Self(Arc::new(Shared {
            limit: limit.clamp(1, 128),
            state: Mutex::new(State { active: 0, peak: 0 }),
            changed: Condvar::new(),
        }))
    }
    pub fn global() -> Self {
        GLOBAL
            .get_or_init(|| {
                let cores = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
                    .clamp(1, 128);
                Self::new(cores.saturating_sub(1).max(1))
            })
            .clone()
    }
    pub fn held_by_current_thread(&self) -> bool {
        let key = Arc::as_ptr(&self.0) as usize;
        HELD.with(|held| held.borrow().get(&key).copied().unwrap_or(0) > 0)
    }
    pub fn limit(&self) -> usize {
        self.0.limit
    }
    pub fn active(&self) -> usize {
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active
    }
    pub fn peak(&self) -> usize {
        self.0.state.lock().unwrap_or_else(|p| p.into_inner()).peak
    }
    pub fn acquire(
        &self,
        token: &CancellationToken,
        deadline: Instant,
    ) -> Result<CpuPermit, AdmissionError> {
        self.acquire_checked(deadline, || token.is_cancelled())
    }
    /// Validator must be quick/nonblocking; no governor/resource lock may be
    /// acquired recursively from the validator.
    pub fn acquire_checked(
        &self,
        deadline: Instant,
        cancelled: impl Fn() -> bool,
    ) -> Result<CpuPermit, AdmissionError> {
        let key = Arc::as_ptr(&self.0) as usize;
        if cancelled() {
            return Err(AdmissionError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(AdmissionError::Timeout);
        }
        if HELD.with(|held| {
            let mut held = held.borrow_mut();
            if let Some(count) = held.get_mut(&key) {
                *count += 1;
                true
            } else {
                false
            }
        }) {
            return Ok(CpuPermit {
                shared: Arc::clone(&self.0),
                key,
                _not_send: PhantomData,
            });
        }
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if cancelled() {
                return Err(AdmissionError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(AdmissionError::Timeout);
            }
            if state.active < self.0.limit {
                state.active += 1;
                state.peak = state.peak.max(state.active);
                HELD.with(|held| {
                    held.borrow_mut().insert(key, 1);
                });
                return Ok(CpuPermit {
                    shared: Arc::clone(&self.0),
                    key,
                    _not_send: PhantomData,
                });
            }
            state = self
                .0
                .changed
                .wait_timeout(state, remaining.min(Duration::from_millis(5)))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}
/// Thread-affine: this count must be dropped on the synchronous host owner.
pub struct CpuPermit {
    shared: Arc<Shared>,
    key: usize,
    _not_send: PhantomData<Rc<()>>,
}
impl Drop for CpuPermit {
    fn drop(&mut self) {
        let last = HELD.with(|held| {
            let mut held = held.borrow_mut();
            let Some(count) = held.get_mut(&self.key) else {
                return false;
            };
            *count -= 1;
            if *count == 0 {
                held.remove(&self.key);
                true
            } else {
                false
            }
        });
        if last {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.active -= 1;
            self.shared.changed.notify_all();
        }
    }
}

#[derive(Clone)]
pub struct ByteBudget(Arc<(usize, Mutex<usize>, Condvar)>);
pub struct BytePermit {
    budget: ByteBudget,
    bytes: usize,
}
impl ByteBudget {
    pub fn new(limit: usize) -> Self {
        Self(Arc::new((limit, Mutex::new(0), Condvar::new())))
    }
    pub fn limit(&self) -> usize {
        self.0 .0
    }
    pub fn used(&self) -> usize {
        *self.0 .1.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn try_acquire(&self, bytes: usize) -> Result<BytePermit, AdmissionError> {
        let mut used = self.0 .1.lock().unwrap_or_else(|p| p.into_inner());
        if bytes > self.0 .0.saturating_sub(*used) {
            return Err(AdmissionError::Busy);
        }
        *used += bytes;
        Ok(BytePermit {
            budget: self.clone(),
            bytes,
        })
    }
}
impl Drop for BytePermit {
    fn drop(&mut self) {
        let mut used = self.budget.0 .1.lock().unwrap_or_else(|p| p.into_inner());
        *used -= self.bytes;
        self.budget.0 .2.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_legacy_javascript_modules_are_resolved_by_basename() {
        assert!(
            bundled_js_module("https://source.invalid/lib/cat.js?cache=1")
                .is_some_and(|text| !text.is_empty())
        );
        assert!(
            bundled_js_module("https://source.invalid/lib/crypto-js.js#v1")
                .is_some_and(|text| !text.is_empty())
        );
        assert!(bundled_js_module("https://source.invalid/other.js").is_none());
    }

    #[test]
    fn nested_host_permits_release_only_after_last_guard() {
        let governor = CpuGovernor::new(1);
        let token = CancellationToken::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        let first = governor.acquire(&token, deadline).unwrap();
        let second = governor.acquire(&token, deadline).unwrap();
        assert_eq!(governor.active(), 1);
        drop(first);
        assert_eq!(governor.active(), 1);
        drop(second);
        assert_eq!(governor.active(), 0);
    }
    #[test]
    fn shared_governor_bounds_different_pools_and_cancelled_waiters() {
        let governor = CpuGovernor::new(1);
        let token = CancellationToken::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        let first = governor.acquire(&token, deadline).unwrap();
        let other = governor.clone();
        let cancel = token.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            tx.send(other.acquire(&cancel, deadline).err()).unwrap();
        });
        token.cancel();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Some(AdmissionError::Cancelled)
        );
        thread.join().unwrap();
        drop(first);
        assert_eq!(governor.peak(), 1);
    }
    #[test]
    fn byte_admission_preserves_capacity_until_owner_drop() {
        let budget = ByteBudget::new(48);
        let first = budget.try_acquire(24).unwrap();
        let second = budget.try_acquire(24).unwrap();
        assert!(budget.try_acquire(1).is_err());
        drop(first);
        assert_eq!(budget.used(), 24);
        drop(second);
        assert_eq!(budget.used(), 0);
    }
}
