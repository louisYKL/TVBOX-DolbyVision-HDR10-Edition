//! Cancel/deadline-aware Python IPC pipes. On Unix the owned pipe endpoints are
//! nonblocking and polled in short intervals, so an escaped grandchild retaining
//! stdout cannot indefinitely strand a watchdog's reader-thread join.

use crate::CancellationToken;
use std::io::{self, Read, Write};
use std::process::{ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone)]
pub(crate) struct Control {
    pub abort: Arc<AtomicBool>,
    pub token: CancellationToken,
    pub deadline: Instant,
}
impl Control {
    fn check(&self) -> io::Result<()> {
        if self.abort.load(Ordering::Acquire) || self.token.is_cancelled() {
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "crawler IPC cancelled",
            ))
        } else if Instant::now() >= self.deadline {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "crawler IPC deadline",
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        returned: i16,
    }
    #[cfg(target_os = "android")]
    type Nfds = u32;
    #[cfg(not(target_os = "android"))]
    type Nfds = usize;
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
        fn poll(fds: *mut PollFd, count: Nfds, timeout: i32) -> i32;
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    const NONBLOCK: i32 = 0x800;
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    const NONBLOCK: i32 = 0x4;
    pub(super) fn nonblocking(pipe: &impl AsRawFd) -> io::Result<()> {
        let fd = pipe.as_raw_fd();
        let flags = unsafe { fcntl(fd, 3) };
        if flags < 0 || unsafe { fcntl(fd, 4, flags | NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    pub(super) fn ready(pipe: &impl AsRawFd, write: bool, control: &Control) -> io::Result<()> {
        loop {
            control.check()?;
            let mut descriptor = PollFd {
                fd: pipe.as_raw_fd(),
                events: if write { 4 } else { 1 },
                returned: 0,
            };
            let result = unsafe { poll(&mut descriptor, 1, 10) };
            if result > 0 {
                return Ok(());
            }
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}
pub(crate) struct Input {
    pipe: ChildStdin,
    control: Control,
}
pub(crate) struct Output {
    pipe: ChildStdout,
    control: Control,
}
impl Input {
    pub(crate) fn new(pipe: ChildStdin, control: Control) -> io::Result<Self> {
        #[cfg(unix)]
        unix::nonblocking(&pipe)?;
        Ok(Self { pipe, control })
    }
    pub(crate) fn into_inner(self) -> ChildStdin {
        self.pipe
    }
}
impl Output {
    pub(crate) fn new(pipe: ChildStdout, control: Control) -> io::Result<Self> {
        #[cfg(unix)]
        unix::nonblocking(&pipe)?;
        Ok(Self { pipe, control })
    }
    pub(crate) fn into_inner(self) -> ChildStdout {
        self.pipe
    }
}
impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        loop {
            self.control.check()?;
            #[cfg(unix)]
            unix::ready(&self.pipe, true, &self.control)?;
            match self.pipe.write(bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => {
                    self.control.check()?;
                    return result;
                }
            }
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.control.check()?;
        self.pipe.flush()
    }
}
impl Read for Output {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        loop {
            self.control.check()?;
            #[cfg(unix)]
            unix::ready(&self.pipe, false, &self.control)?;
            match self.pipe.read(bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => {
                    self.control.check()?;
                    return result;
                }
            }
        }
    }
}
