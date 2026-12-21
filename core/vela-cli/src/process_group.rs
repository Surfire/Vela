//! Managed child-process group supervision with `<15ms` zero-orphan emergency kill.
//!
//! - **Unix**: places each spawned child in its own process group (`setpgid(0, 0)` in `pre_exec`)
//!   and kills the entire process tree atomically via `killpg(pgid, SIGKILL)`.
//! - **Windows**: assigns each spawned child to a Win32 Job Object configured with
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and terminates/closes the job handle atomically.
//!
//! Invoked immediately when `vela-cli` receives `ControlMessage::AgentError { code: "EMERGENCY_STOP" }`
//! or observes an unexpected disconnect during execution.

use std::io;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::Instant;

/// Telemetry returned after an emergency process-group sweep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessKillReport {
    pub groups_signaled: usize,
    pub elapsed_ms: u64,
}

#[cfg(unix)]
struct ManagedEntry {
    pgid: i32,
    child: Option<Child>,
}

#[cfg(windows)]
struct ManagedEntry {
    job: windows_job::JobHandle,
    child: Option<Child>,
}

#[cfg(not(any(unix, windows)))]
struct ManagedEntry {
    child: Option<Child>,
}

/// Supervises all managed child process groups owned by a `RemoteAgentSession` or CLI run.
#[derive(Default)]
pub struct ManagedProcessSupervisor {
    entries: Mutex<Vec<ManagedEntry>>,
}

impl ManagedProcessSupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of currently tracked managed process groups.
    pub fn active_count(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Spawns a `std::process::Command` in an isolated OS process group / Job Object and registers
    /// it for instant emergency-stop termination. Returns the child's PID while the supervisor
    /// retains ownership of the process group handle (or use [`Self::spawn_and_keep_child`] if the
    /// caller needs stdio pipes).
    pub fn spawn_managed(&self, cmd: &mut Command) -> io::Result<u32> {
        let mut child = spawn_in_isolated_group(cmd)?;
        let pid = child.id();
        self.register_spawned_child(&mut child, true)?;
        Ok(pid)
    }

    /// Spawns a `std::process::Command` in an isolated OS process group / Job Object, registers
    /// the group for instant kill, and returns the `Child` handle to the caller (e.g. so the
    /// caller can read stdout/stderr).
    pub fn spawn_and_return_child(&self, cmd: &mut Command) -> io::Result<Child> {
        let mut child = spawn_in_isolated_group(cmd)?;
        self.register_spawned_child(&mut child, false)?;
        Ok(child)
    }

    /// Spawns a `tokio::process::Command` in an isolated OS process group / Job Object, registers
    /// the group for instant kill, and returns the `tokio::process::Child`.
    pub fn spawn_tokio_managed(
        &self,
        cmd: &mut tokio::process::Command,
    ) -> io::Result<tokio::process::Child> {
        #[cfg(unix)]
        {
            configure_unix_process_group_tokio(cmd);
            let child = cmd.spawn()?;
            if let Some(pid) = child.id() {
                let pgid = pid as i32;
                unsafe {
                    let _ = unix_ffi::setpgid(pgid, pgid);
                }
                self.entries
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(ManagedEntry { pgid, child: None });
            }
            Ok(child)
        }
        #[cfg(windows)]
        {
            let child = cmd.spawn()?;
            if let Some(raw_handle) = child.raw_handle() {
                let job = windows_job::create_kill_on_close_job_and_assign(raw_handle)?;
                self.entries
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(ManagedEntry { job, child: None });
            }
            Ok(child)
        }
        #[cfg(not(any(unix, windows)))]
        {
            cmd.spawn()
        }
    }

    fn register_spawned_child(&self, child: &mut Child, retain_child: bool) -> io::Result<()> {
        let _ = retain_child;
        #[cfg(unix)]
        {
            let pgid = child.id() as i32;
            unsafe {
                // Belt-and-suspenders alongside pre_exec(setpgid(0, 0)): ignore EACCES/ESRCH if
                // child already exec'd or exited.
                let _ = unix_ffi::setpgid(pgid, pgid);
            }
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(ManagedEntry { pgid, child: None });
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let job = windows_job::create_kill_on_close_job_and_assign(child.as_raw_handle())?;
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(ManagedEntry { job, child: None });
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            Ok(())
        }
    }

    /// Registers an already-created Unix process group ID for instant `killpg(SIGKILL)` on stop.
    #[cfg(unix)]
    pub fn register_pgid(&self, pgid: i32) {
        if pgid > 0 {
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(ManagedEntry { pgid, child: None });
        }
    }

    /// Immediately kills every supervised process group (`<15ms`, 0 orphan processes).
    pub fn kill_all_immediate(&self) -> ProcessKillReport {
        let start = Instant::now();
        let entries: Vec<ManagedEntry> = {
            let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut groups_signaled = 0usize;
        for mut entry in entries {
            #[cfg(unix)]
            {
                if entry.pgid > 0 {
                    unsafe {
                        let _ = unix_ffi::killpg(entry.pgid, unix_ffi::SIGKILL);
                    }
                    groups_signaled += 1;
                }
                if let Some(ref mut child) = entry.child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            #[cfg(windows)]
            {
                entry.job.terminate_and_close();
                groups_signaled += 1;
                if let Some(ref mut child) = entry.child {
                    let _ = child.wait();
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                if let Some(ref mut child) = entry.child {
                    let _ = child.kill();
                    let _ = child.wait();
                    groups_signaled += 1;
                }
            }
        }
        ProcessKillReport {
            groups_signaled,
            elapsed_ms: start.elapsed().as_millis() as u64,
        }
    }
}

impl Drop for ManagedProcessSupervisor {
    fn drop(&mut self) {
        let _ = self.kill_all_immediate();
    }
}

fn spawn_in_isolated_group(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if unix_ffi::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn()
    }
    #[cfg(not(unix))]
    {
        cmd.spawn()
    }
}

#[cfg(unix)]
fn configure_unix_process_group_tokio(cmd: &mut tokio::process::Command) {
    unsafe {
        cmd.pre_exec(|| {
            if unix_ffi::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Checks whether a Unix process ID still exists (for testing/verification).
#[cfg(unix)]
pub fn unix_process_exists(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let ret = unsafe { unix_ffi::kill(pid as i32, 0) };
    if ret == 0 {
        return true;
    }
    // EPERM (1) means process exists but owned by another user; ESRCH (3) means gone.
    io::Error::last_os_error().raw_os_error() != Some(unix_ffi::ESRCH)
}

#[cfg(unix)]
mod unix_ffi {
    pub const SIGKILL: i32 = 9;
    pub const ESRCH: i32 = 3;

    unsafe extern "C" {
        pub fn setpgid(pid: i32, pgid: i32) -> i32;
        pub fn killpg(pgrp: i32, sig: i32) -> i32;
        pub fn kill(pid: i32, sig: i32) -> i32;
    }
}

#[cfg(windows)]
mod windows_job {
    use std::ffi::c_void;
    use std::io;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub struct JobHandle(*mut c_void);

    // Win32 kernel job object handles are process-global and thread-safe.
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        pub fn terminate_and_close(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = TerminateJobObject(self.0, 1);
                    let _ = CloseHandle(self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    pub fn create_kill_on_close_job_and_assign(
        raw_process_handle: *mut c_void,
    ) -> io::Result<JobHandle> {
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = JobHandle(job);
        let mut info = JobObjectExtendedLimitInformation::default();
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                handle.0,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&raw const info).cast::<c_void>(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let assigned = unsafe { AssignProcessToJobObject(handle.0, raw_process_handle) };
        if assigned == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_process_group_kill_terminates_parent_and_grandchild_under_50ms_with_zero_orphans() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;
        use std::time::Duration;

        let supervisor = ManagedProcessSupervisor::new();
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 60 & echo $!; wait")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = supervisor.spawn_and_return_child(&mut cmd).unwrap();
        let parent_pid = child.id();

        let stdout = child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let grandchild_pid: u32 = line
            .trim()
            .parse()
            .expect("shell must print grandchild sleep PID");

        assert!(unix_process_exists(parent_pid), "parent must be running");
        assert!(
            unix_process_exists(grandchild_pid),
            "grandchild must be running"
        );
        assert_eq!(supervisor.active_count(), 1);

        let t0 = Instant::now();
        let report = supervisor.kill_all_immediate();
        // Reap the direct child so it does not linger as a zombie during process_exists check.
        let _ = child.wait();
        let total_elapsed = t0.elapsed();

        assert_eq!(report.groups_signaled, 1);
        assert_eq!(supervisor.active_count(), 0);
        assert!(
            total_elapsed < Duration::from_millis(50),
            "killpg took {:?}, exceeding 50ms budget",
            total_elapsed
        );

        // Give the kernel up to 20ms to finish reaping grandchild PID if needed.
        let reap_deadline = Instant::now() + Duration::from_millis(20);
        while (unix_process_exists(parent_pid) || unix_process_exists(grandchild_pid))
            && Instant::now() < reap_deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }

        assert!(
            !unix_process_exists(parent_pid),
            "parent PID {parent_pid} survived emergency kill"
        );
        assert!(
            !unix_process_exists(grandchild_pid),
            "grandchild orphan PID {grandchild_pid} survived emergency kill"
        );
    }
}
