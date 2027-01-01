//! One render owner, one coalesced pending frame, no frame backlog.
//!
//! Android callbacks submit snapshots and owned window references. `flush()`
//! cancels pending draws and waits for the current draw AND target destruction,
//! so a Surface destruction callback cannot return while Rust still touches it.

use crate::shell::TvboxShellSnapshot;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawResult {
    Complete,
    /// Submitted frame with an active finite focus/press transition. Retain only
    /// the latest target and pace the next frame without a settled/idle timer.
    Animate,
    Retry,
    Failed,
}

pub(crate) trait FrameTarget: Send + 'static {
    type Owner: Default;
    fn render(&mut self, snapshot: &TvboxShellSnapshot, owner: &mut Self::Owner) -> DrawResult;
    fn reset(owner: &mut Self::Owner);
}

struct Job<T> {
    target: T,
    snapshot: TvboxShellSnapshot,
    sequence: u64,
}

struct State<T> {
    pending: Option<Job<T>>,
    active: bool,
    reset: bool,
    stopping: bool,
    submitted: u64,
    completed: u64,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

pub(crate) struct RenderWorker<T: FrameTarget> {
    shared: Arc<Shared<T>>,
    worker: Option<JoinHandle<()>>,
}

impl<T: FrameTarget> RenderWorker<T> {
    pub(crate) fn new() -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                pending: None,
                active: false,
                reset: false,
                stopping: false,
                submitted: 0,
                completed: 0,
            }),
            changed: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("tvbox-native-render".into())
            .stack_size(tvbox_compat::DeviceTopology::detect().worker_stack_bytes)
            .spawn(move || render_loop(worker_shared))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// A new frame replaces the pending frame rather than allocating a queue.
    /// `wait` is used for NDK's synchronous redraw-needed callback only.
    pub(crate) fn submit(&self, target: T, snapshot: TvboxShellSnapshot, wait: bool) {
        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.stopping {
            return;
        }
        state.submitted = state.submitted.saturating_add(1);
        let sequence = state.submitted;
        state.pending = Some(Job {
            target,
            snapshot,
            sequence,
        });
        self.shared.changed.notify_all();
        if wait {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while state.completed < sequence && !state.stopping {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                state = self
                    .shared
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
            }
        }
    }

    pub(crate) fn flush(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.pending.take();
        state.reset = true;
        self.shared.changed.notify_all();
        while state.active || state.reset {
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|p| p.into_inner());
        }
        state.completed = state.submitted;
        self.shared.changed.notify_all();
    }
}

impl<T: FrameTarget> Drop for RenderWorker<T> {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.stopping = true;
            state.pending.take();
            self.shared.changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn render_loop<T: FrameTarget>(shared: Arc<Shared<T>>) {
    // Owner (including !Send EGL/GL state) is born and destroyed on this thread.
    let mut owner = T::Owner::default();
    crate::ndk::android_log("render thread started");
    loop {
        let command = {
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if state.stopping {
                    drop(state);
                    T::reset(&mut owner);
                    return;
                }
                if state.reset {
                    state.active = true;
                    break None;
                }
                if let Some(job) = state.pending.take() {
                    state.active = true;
                    break Some(job);
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|p| p.into_inner());
            }
        };
        let Some(mut job) = command else {
            crate::ndk::android_log("render reset");
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| T::reset(&mut owner)));
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.reset = false;
            state.active = false;
            shared.changed.notify_all();
            continue;
        };
        let sequence = job.sequence;
        crate::ndk::android_log(&format!(
            "render job seq={} surface={}x{}",
            sequence, job.snapshot.surface_width, job.snapshot.surface_height
        ));
        // Host/test panics must not strand a Surface destruction waiter. Android
        // release builds use panic=abort; platform callbacks must never panic.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            job.target.render(&job.snapshot, &mut owner)
        }))
        .unwrap_or(DrawResult::Failed);
        crate::ndk::android_log(&format!("render result seq={} {:?}", sequence, result));
        if result == DrawResult::Retry || result == DrawResult::Animate {
            let animate = result == DrawResult::Animate;
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.active = false;
            if animate {
                state.completed = state.completed.max(sequence);
            }
            if !state.stopping && !state.reset && state.pending.is_none() {
                state.pending = Some(job);
            } else {
                drop(job);
            }
            shared.changed.notify_all();
            if !state.stopping && !state.reset {
                let _ = shared
                    .changed
                    .wait_timeout(
                        state,
                        std::time::Duration::from_millis(if animate { 16 } else { 5 }),
                    )
                    .unwrap_or_else(|p| p.into_inner());
            }
            continue;
        }
        drop(job); // ANativeWindow_release must complete BEFORE active becomes false.
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        state.active = false;
        state.completed = state.completed.max(sequence);
        shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::time::Duration;

    struct Target {
        rendered: Sender<u64>,
        dropped: Sender<u64>,
        gate: Option<Receiver<()>>,
        id: u64,
        panic: bool,
    }
    impl FrameTarget for Target {
        type Owner = ();
        fn reset(_: &mut Self::Owner) {}
        fn render(&mut self, _: &TvboxShellSnapshot, _: &mut Self::Owner) -> DrawResult {
            let _ = self.rendered.send(self.id);
            if let Some(gate) = self.gate.take() {
                gate.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            assert!(!self.panic, "test render panic");
            DrawResult::Complete
        }
    }
    impl Drop for Target {
        fn drop(&mut self) {
            let _ = self.dropped.send(self.id);
        }
    }

    #[test]
    fn coalesces_pending_frames_and_flush_releases_every_target() {
        let worker = RenderWorker::new().unwrap();
        let (rendered_tx, rendered) = channel();
        let (dropped_tx, dropped) = channel();
        let (gate_tx, gate) = channel();
        let target = |id, gate| Target {
            rendered: rendered_tx.clone(),
            dropped: dropped_tx.clone(),
            gate,
            id,
            panic: false,
        };
        worker.submit(target(1, Some(gate)), TvboxShellSnapshot::default(), false);
        assert_eq!(rendered.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
        worker.submit(target(2, None), TvboxShellSnapshot::default(), false);
        worker.submit(target(3, None), TvboxShellSnapshot::default(), false);
        assert_eq!(dropped.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
        gate_tx.send(()).unwrap();
        worker.submit(target(4, None), TvboxShellSnapshot::default(), true);
        worker.flush();
        let mut released = Vec::new();
        for _ in 0..3 {
            released.push(dropped.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        released.sort_unstable();
        assert_eq!(released, vec![1, 3, 4]);
    }

    #[test]
    fn destruction_waits_until_active_window_reference_is_released() {
        let worker = RenderWorker::new().unwrap();
        let (rendered_tx, rendered) = channel();
        let (dropped_tx, dropped) = channel();
        let (gate_tx, gate) = channel();
        worker.submit(
            Target {
                rendered: rendered_tx,
                dropped: dropped_tx,
                gate: Some(gate),
                id: 1,
                panic: false,
            },
            TvboxShellSnapshot::default(),
            false,
        );
        rendered.recv_timeout(Duration::from_secs(2)).unwrap();
        let (done_tx, done) = channel();
        let join = thread::spawn(move || {
            worker.flush();
            done_tx.send(()).unwrap();
        });
        assert!(done.recv_timeout(Duration::from_millis(30)).is_err());
        gate_tx.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(dropped.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
        join.join().unwrap();
    }

    struct AnimatedTarget {
        frames: Sender<u32>,
        dropped: Sender<()>,
        count: u32,
        limit: u32,
    }
    impl FrameTarget for AnimatedTarget {
        type Owner = ();
        fn reset(_: &mut Self::Owner) {}
        fn render(&mut self, _: &TvboxShellSnapshot, _: &mut Self::Owner) -> DrawResult {
            self.count += 1;
            self.frames.send(self.count).unwrap();
            if self.count < self.limit {
                DrawResult::Animate
            } else {
                DrawResult::Complete
            }
        }
    }
    impl Drop for AnimatedTarget {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }
    #[test]
    fn bounded_animation_settles_without_an_idle_render_backlog() {
        let worker = RenderWorker::new().unwrap();
        let (frames_tx, frames) = channel();
        let (dropped_tx, dropped) = channel();
        worker.submit(
            AnimatedTarget {
                frames: frames_tx,
                dropped: dropped_tx,
                count: 0,
                limit: 3,
            },
            TvboxShellSnapshot::default(),
            true,
        );
        for expected in 1..=3 {
            assert_eq!(
                frames.recv_timeout(Duration::from_secs(2)).unwrap(),
                expected
            );
        }
        dropped.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(frames.recv_timeout(Duration::from_millis(50)).is_err());
        worker.flush();
    }
    #[test]
    fn flush_cancels_an_active_animation_and_releases_its_target() {
        let worker = RenderWorker::new().unwrap();
        let (frames_tx, frames) = channel();
        let (dropped_tx, dropped) = channel();
        worker.submit(
            AnimatedTarget {
                frames: frames_tx,
                dropped: dropped_tx,
                count: 0,
                limit: u32::MAX,
            },
            TvboxShellSnapshot::default(),
            true,
        );
        frames.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.flush();
        dropped.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    #[test]
    fn host_render_panic_does_not_strand_flush() {
        let worker = RenderWorker::new().unwrap();
        let (rendered_tx, _) = channel();
        let (dropped_tx, dropped) = channel();
        worker.submit(
            Target {
                rendered: rendered_tx,
                dropped: dropped_tx,
                gate: None,
                id: 1,
                panic: true,
            },
            TvboxShellSnapshot::default(),
            true,
        );
        worker.flush();
        assert_eq!(dropped.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    }
}
