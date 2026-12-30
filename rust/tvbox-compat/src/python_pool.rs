//! Isolated Python/Pyramid subprocess worker pool (capped at 2 processes).
//!
//! Never embeds CPython into the Android app process. Each worker is an isolated
//! OS child process communicating via length-prefixed UTF-8 frames over stdin/stdout.
//! On timeout, cancellation, or playback preemption, the hung subprocess is killed
//! (`SIGKILL` / `TerminateProcess`) and reaped cleanly.

use crate::python_ipc::{Control, Input, Output};
use crate::scheduler::CancellationToken;
use crate::subprocess::GuardedChild;
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::io::{self, Read, Write};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Hard cap on isolated Python subprocesses (memory & thermal budget).
pub const MAX_PYTHON_WORKERS: usize = 2;
/// Maximum single IPC frame payload (4 MiB).
pub const MAX_IPC_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Default per-call watchdog timeout (5 seconds).
pub const DEFAULT_PYTHON_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PythonRequest {
    pub source_id: String,
    pub payload: Vec<u8>,
    pub timeout: Duration,
}

impl PythonRequest {
    pub fn new(source_id: impl Into<String>, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            source_id: source_id.into(),
            payload: payload.into(),
            timeout: DEFAULT_PYTHON_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PythonPoolError {
    FrameTooLarge { size: usize, limit: usize },
    InvalidWorkerCount,
    Busy,
    Cancelled,
    Timeout,
    Shutdown,
    ProcessError(String),
}

impl fmt::Display for PythonPoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge { size, limit } => {
                write!(f, "IPC frame size {size} exceeds limit {limit}")
            }
            Self::InvalidWorkerCount => f.write_str("python worker count must be 1..=2"),
            Self::Busy => f.write_str("python worker pool is busy"),
            Self::Cancelled => f.write_str("python request cancelled"),
            Self::Timeout => f.write_str("python request timed out"),
            Self::Shutdown => f.write_str("python worker pool shut down"),
            Self::ProcessError(msg) => write!(f, "python subprocess error: {msg}"),
        }
    }
}

impl std::error::Error for PythonPoolError {}

fn ipc_error(error: io::Error) -> PythonPoolError {
    match error.kind() {
        io::ErrorKind::TimedOut => PythonPoolError::Timeout,
        io::ErrorKind::ConnectionAborted => PythonPoolError::Cancelled,
        _ => PythonPoolError::ProcessError(error.to_string()),
    }
}

/// Write one length-prefixed frame (`u32` big-endian + payload).
pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), PythonPoolError> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(PythonPoolError::FrameTooLarge {
            size: payload.len(),
            limit: MAX_IPC_FRAME_BYTES,
        });
    }
    let header = (payload.len() as u32).to_be_bytes();
    writer
        .write_all(&header)
        .and_then(|_| writer.write_all(payload))
        .and_then(|_| writer.flush())
        .map_err(ipc_error)
}

/// Read one bounded length-prefixed frame (`u32` big-endian + payload).
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Vec<u8>, PythonPoolError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header).map_err(ipc_error)?;
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(PythonPoolError::FrameTooLarge {
            size: len,
            limit: MAX_IPC_FRAME_BYTES,
        });
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).map_err(ipc_error)?;
    Ok(body)
}

/// Command specification used to spawn each isolated Python/Pyramid worker.
#[derive(Clone, Debug)]
pub struct WorkerCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl WorkerCommand {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }
}

struct LiveChild {
    child: GuardedChild,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl LiveChild {
    fn spawn(cmd: &WorkerCommand) -> Result<Self, PythonPoolError> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = GuardedChild::spawn(&mut command)
            .map_err(|e| PythonPoolError::ProcessError(format!("spawn failed: {e}")))?;
        let stdin = child
            .take_stdin()
            .ok_or_else(|| PythonPoolError::ProcessError("missing child stdin".into()))?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| PythonPoolError::ProcessError("missing child stdout".into()))?;
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    fn kill_and_reap(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct PoolState {
    idle_workers: VecDeque<Option<LiveChild>>,
    active_sources: HashSet<String>,
    shutdown: bool,
}

/// Isolated subprocess pool for Python/Pyramid crawlers.
///
/// Guarantees:
/// - At most `max_workers` (<=2) worker interpreters exist; watchdog cleanup also
///   terminates descendants still in the worker's process group/Windows Job.
/// - Same `source_id` requests are serialized; distinct sources run in parallel.
/// - Hung or cancelled requests kill the worker subprocess and replace it with an
///   empty slot so the next call spawns a fresh process.
pub struct PythonPool {
    command: WorkerCommand,
    max_workers: usize,
    state: Arc<(Mutex<PoolState>, Condvar)>,
}

impl PythonPool {
    pub fn new(command: WorkerCommand, max_workers: usize) -> Result<Self, PythonPoolError> {
        if max_workers == 0 || max_workers > MAX_PYTHON_WORKERS {
            return Err(PythonPoolError::InvalidWorkerCount);
        }
        let mut idle_workers = VecDeque::with_capacity(max_workers);
        for _ in 0..max_workers {
            idle_workers.push_back(None);
        }
        Ok(Self {
            command,
            max_workers,
            state: Arc::new((
                Mutex::new(PoolState {
                    idle_workers,
                    active_sources: HashSet::new(),
                    shutdown: false,
                }),
                Condvar::new(),
            )),
        })
    }

    pub fn max_workers(&self) -> usize {
        self.max_workers
    }

    /// Execute one framed request on an isolated subprocess with watchdog timeout
    /// and cancellation support.
    pub fn execute(
        &self,
        request: PythonRequest,
        token: &CancellationToken,
    ) -> Result<Vec<u8>, PythonPoolError> {
        if request.payload.len() > MAX_IPC_FRAME_BYTES {
            return Err(PythonPoolError::FrameTooLarge {
                size: request.payload.len(),
                limit: MAX_IPC_FRAME_BYTES,
            });
        }
        if token.is_cancelled() {
            return Err(PythonPoolError::Cancelled);
        }

        if request.source_id.is_empty()
            || request.source_id.len() > 4096
            || request.source_id.chars().any(char::is_control)
        {
            return Err(PythonPoolError::ProcessError(
                "invalid Python source identifier".into(),
            ));
        }
        if request.timeout.is_zero() {
            return Err(PythonPoolError::Timeout);
        }
        let deadline = Instant::now()
            .checked_add(request.timeout.min(DEFAULT_PYTHON_TIMEOUT))
            .ok_or(PythonPoolError::Timeout)?;
        let slot = self.acquire_slot(&request.source_id, deadline, token)?;
        let _source_guard = SourceGuard {
            source_id: request.source_id.clone(),
            state: Arc::clone(&self.state),
        };

        let worker = match slot {
            Some(existing) => existing,
            None => match LiveChild::spawn(&self.command) {
                Ok(child) => child,
                Err(err) => {
                    self.release_slot(None);
                    return Err(err);
                }
            },
        };

        // Run the blocking IPC exchange on a short-lived helper thread so the caller
        // can enforce hard timeout and CancellationToken preemption by killing the child.
        let pid = worker.child.id();
        let control = Control {
            abort: worker.child.abort_signal(),
            token: token.clone(),
            deadline,
        };
        let payload = request.payload;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let child_handle = Arc::new(Mutex::new(Some(worker.child)));
        let killer_handle = Arc::clone(&child_handle);

        let mut stdin = Input::new(worker.stdin, control.clone()).map_err(|error| {
            kill_shared(&killer_handle);
            self.release_slot(None);
            PythonPoolError::ProcessError(error.to_string())
        })?;
        let mut stdout = Output::new(worker.stdout, control).map_err(|error| {
            kill_shared(&killer_handle);
            self.release_slot(None);
            PythonPoolError::ProcessError(error.to_string())
        })?;
        let io_thread = thread::Builder::new()
            .name(format!("tvbox-py-ipc-{pid}"))
            .stack_size(if cfg!(target_pointer_width = "64") {
                512 * 1024
            } else {
                256 * 1024
            })
            .spawn(move || {
                let res = write_frame(&mut stdin, &payload).and_then(|_| read_frame(&mut stdout));
                let _ = tx.send((res, stdin.into_inner(), stdout.into_inner()));
            })
            .map_err(|e| {
                if let Some(mut c) = child_handle
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                self.release_slot(None);
                PythonPoolError::ProcessError(e.to_string())
            })?;

        loop {
            if token.is_cancelled() {
                kill_shared(&killer_handle);
                let _ = io_thread.join();
                self.release_slot(None);
                return Err(PythonPoolError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                kill_shared(&killer_handle);
                let _ = io_thread.join();
                self.release_slot(None);
                return Err(PythonPoolError::Timeout);
            }
            let wait = (deadline - now).min(Duration::from_millis(10));
            match rx.recv_timeout(wait) {
                Ok((Ok(response), stdin, stdout)) => {
                    let _ = io_thread.join();
                    let child = child_handle
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take();
                    if let Some(child) = child {
                        self.release_slot(Some(LiveChild {
                            child,
                            stdin,
                            stdout,
                        }));
                    } else {
                        self.release_slot(None);
                    }
                    return if token.is_cancelled() {
                        Err(PythonPoolError::Cancelled)
                    } else {
                        Ok(response)
                    };
                }
                Ok((Err(err), _, _)) => {
                    kill_shared(&killer_handle);
                    let _ = io_thread.join();
                    self.release_slot(None);
                    return Err(err);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    kill_shared(&killer_handle);
                    let _ = io_thread.join();
                    self.release_slot(None);
                    return Err(PythonPoolError::ProcessError(
                        "IPC thread disconnected".into(),
                    ));
                }
            }
        }
    }

    fn acquire_slot(
        &self,
        source_id: &str,
        deadline: Instant,
        token: &CancellationToken,
    ) -> Result<Option<LiveChild>, PythonPoolError> {
        let (lock, changed) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if guard.shutdown {
                return Err(PythonPoolError::Shutdown);
            }
            if token.is_cancelled() {
                return Err(PythonPoolError::Cancelled);
            }
            if !guard.active_sources.contains(source_id) {
                if let Some(slot) = guard.idle_workers.pop_front() {
                    guard.active_sources.insert(source_id.to_string());
                    return Ok(slot);
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(PythonPoolError::Timeout);
            }
            let wait = (deadline - now).min(Duration::from_millis(10));
            let (next, _) = changed
                .wait_timeout(guard, wait)
                .unwrap_or_else(|p| p.into_inner());
            guard = next;
        }
    }

    fn release_slot(&self, worker: Option<LiveChild>) {
        let (lock, changed) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        if guard.shutdown {
            if let Some(child) = worker {
                child.kill_and_reap();
            }
        } else {
            guard.idle_workers.push_back(worker);
        }
        changed.notify_all();
    }
}

impl Drop for PythonPool {
    fn drop(&mut self) {
        let (lock, changed) = &*self.state;
        let mut to_kill = Vec::new();
        {
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            guard.shutdown = true;
            while let Some(slot) = guard.idle_workers.pop_front() {
                if let Some(child) = slot {
                    to_kill.push(child);
                }
            }
        }
        changed.notify_all();
        for child in to_kill {
            child.kill_and_reap();
        }
    }
}

struct SourceGuard {
    source_id: String,
    state: Arc<(Mutex<PoolState>, Condvar)>,
}

impl Drop for SourceGuard {
    fn drop(&mut self) {
        let (lock, changed) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        guard.active_sources.remove(&self.source_id);
        changed.notify_all();
    }
}

fn kill_shared(handle: &Arc<Mutex<Option<GuardedChild>>>) {
    if let Some(mut child) = handle.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frame_roundtrip_and_size_bound() {
        let mut buf = Vec::new();
        write_frame(&mut buf, b"{\"ok\":true}").unwrap();
        let decoded = read_frame(&mut Cursor::new(buf)).unwrap();
        assert_eq!(decoded, b"{\"ok\":true}");

        let oversized = vec![0u8; MAX_IPC_FRAME_BYTES + 1];
        assert!(matches!(
            write_frame(&mut Vec::new(), &oversized),
            Err(PythonPoolError::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn worker_count_is_strictly_capped_at_two() {
        let cmd = WorkerCommand::new("python3", vec![]);
        assert_eq!(
            PythonPool::new(cmd.clone(), 0).err(),
            Some(PythonPoolError::InvalidWorkerCount)
        );
        assert_eq!(
            PythonPool::new(cmd.clone(), 3).err(),
            Some(PythonPoolError::InvalidWorkerCount)
        );
        let pool = PythonPool::new(cmd, 2).unwrap();
        assert_eq!(pool.max_workers(), 2);
    }

    #[test]
    fn cancelled_request_never_spawns_process() {
        let pool =
            PythonPool::new(WorkerCommand::new("nonexistent-binary-tvbox", vec![]), 2).unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let res = pool.execute(PythonRequest::new("src-1", b"{}".to_vec()), &token);
        assert_eq!(res, Err(PythonPoolError::Cancelled));
    }
}
