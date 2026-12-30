//! Own a crawler subprocess AND its descendant process tree. Terminating only
//! the interpreter can leave grandchildren holding stdout open and strand an IPC
//! reader. Unix uses a fresh process group; Windows uses a kill-on-close Job.

use std::io;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(crate) struct GuardedChild {
    child: Child,
    reaped: bool,
    abort: Arc<AtomicBool>,
    #[cfg(windows)]
    job: windows::Job,
}
impl GuardedChild {
    pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x00000004);
        }
        let child = command.spawn()?;
        #[cfg(windows)]
        let mut child = child;
        #[cfg(windows)]
        let job = match windows::Job::attach_and_resume(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Self {
            child,
            reaped: false,
            abort: Arc::new(AtomicBool::new(false)),
            #[cfg(windows)]
            job,
        })
    }
    pub(crate) fn abort_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abort)
    }
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }
    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }
    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }
    pub(crate) fn kill(&mut self) -> io::Result<()> {
        self.abort.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            let pid = i32::try_from(self.child.id())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid child PID"))?;
            if unsafe { kill(-pid, 9) } == 0 {
                return Ok(());
            }
            // No surviving group (ESRCH) can race with a child that already exited.
            // Still attempt the normal child termination and reap its status.
            self.child.kill()
        }
        #[cfg(windows)]
        {
            self.job.terminate()
        }
        #[cfg(not(any(unix, windows)))]
        {
            self.child.kill()
        }
    }
    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let result = self.child.wait();
        if result.is_ok() {
            self.reaped = true;
        }
        result
    }
}
impl Drop for GuardedChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.kill();
            let _ = self.wait();
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::NonNull;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        process_user_time: i64,
        job_user_time: i64,
        flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_ops: u64,
        write_ops: u64,
        other_ops: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: IoCounters,
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtResumeProcess(process: *mut c_void) -> i32;
    }

    pub(super) struct Job(NonNull<c_void>);
    // OS Job handles can move between owner/killer threads; access is protected
    // by PythonPool's Child mutex and no arbitrary process can be assigned.
    unsafe impl Send for Job {}
    impl Job {
        pub(super) fn attach_and_resume(child: &Child) -> io::Result<Self> {
            let handle =
                NonNull::new(unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) })
                    .ok_or_else(io::Error::last_os_error)?;
            let job = Self(handle);
            let limits = ExtendedLimits {
                basic: BasicLimits {
                    flags: 0x00002000,
                    ..BasicLimits::default()
                },
                ..ExtendedLimits::default()
            };
            if unsafe {
                SetInformationJobObject(
                    job.0.as_ptr(),
                    9,
                    (&limits as *const ExtendedLimits).cast(),
                    std::mem::size_of::<ExtendedLimits>() as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if unsafe { AssignProcessToJobObject(job.0.as_ptr(), child.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // Spawn suspended so a fast child cannot create an untracked process
            // before assignment to the Job. Resume the owned process only now.
            if unsafe { NtResumeProcess(child.as_raw_handle()) } < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "cannot resume crawler process",
                ));
            }
            Ok(job)
        }
        pub(super) fn terminate(&self) -> io::Result<()> {
            if unsafe { TerminateJobObject(self.0.as_ptr(), 1) } == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0.as_ptr()) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn windows_job_info_layout_matches_sdk() {
            assert_eq!(std::mem::size_of::<IoCounters>(), 48);
            assert_eq!(
                std::mem::size_of::<BasicLimits>(),
                if cfg!(target_pointer_width = "64") {
                    64
                } else {
                    48
                }
            );
            assert_eq!(
                std::mem::size_of::<ExtendedLimits>(),
                if cfg!(target_pointer_width = "64") {
                    144
                } else {
                    112
                }
            );
        }
    }
}
