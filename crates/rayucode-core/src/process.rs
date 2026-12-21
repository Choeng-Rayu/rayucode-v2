//! Windows process liveness and identity helpers shared by storage and
//! application layers.
//!
//! Liveness is deliberately three-valued. A process owned by another user can
//! fail `OpenProcess` with `ERROR_ACCESS_DENIED`; that is [`ProcessLiveness::Unknown`],
//! never a confirmed exit. Callers that retire state use [`is_process_running`]
//! and treat unknown as gone (the historical `platform::is_process_running`
//! behavior), while ownership records use [`ProcessLiveness::is_conservatively_running`]
//! so a live process's records are not discarded on an access error.

use std::time::SystemTime;

/// Result of probing whether `pid` currently names a running process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessLiveness {
    /// The process exists and has not exited.
    Running,
    /// The PID is invalid or belongs to a process that has exited.
    Exited,
    /// The process could not be inspected (for example, access was denied).
    Unknown,
}

impl ProcessLiveness {
    /// Treat only a confirmed exit as not running. Unknown stays conservative
    /// for ownership records that must never delete a live process's marker.
    pub fn is_conservatively_running(self) -> bool {
        !matches!(self, Self::Exited)
    }
}

/// Snapshot of a process probe from a single `OpenProcess` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessInfo {
    pub liveness: ProcessLiveness,
    /// Process creation time, when the query succeeded. Used to reject
    /// ownership records that predate the current owner of a reused PID.
    pub start_time: Option<SystemTime>,
}

/// Probe `pid` once and report liveness plus its creation time when available.
pub fn process_info(pid: u32) -> ProcessInfo {
    if pid == 0 {
        return ProcessInfo {
            liveness: ProcessLiveness::Exited,
            start_time: None,
        };
    }

    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    };

    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        let liveness = classify_windows_open_error(std::io::Error::last_os_error().raw_os_error());
        return ProcessInfo {
            liveness,
            start_time: None,
        };
    }

    // A process handle becomes signaled on exit. `GetExitCodeProcess` cannot
    // distinguish a running process from one that exited with code 259
    // (`STILL_ACTIVE`), so liveness must come from the wait state.
    let liveness = match unsafe { WaitForSingleObject(handle, 0) } {
        WAIT_OBJECT_0 => ProcessLiveness::Exited,
        WAIT_TIMEOUT => ProcessLiveness::Running,
        WAIT_FAILED => classify_windows_open_error(std::io::Error::last_os_error().raw_os_error()),
        _ => ProcessLiveness::Unknown,
    };

    let mut start_time = None;
    if liveness == ProcessLiveness::Running {
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } != 0
        {
            start_time = filetime_to_system_time(creation);
        }
    }

    unsafe {
        CloseHandle(handle);
    }
    ProcessInfo {
        liveness,
        start_time,
    }
}

/// Historical boolean liveness check: only a confirmed running process counts.
/// Unknown (access denied, transient query failure) is reported as not running.
pub fn is_process_running(pid: u32) -> bool {
    process_info(pid).liveness == ProcessLiveness::Running
}

/// Query the live on-disk image path of a Windows process handle via
/// `QueryFullProcessImageNameW`.
///
/// Unlike `std::env::current_exe()` (`GetModuleFileNameW`), which caches the
/// launch path, `QueryFullProcessImageNameW` reflects NTFS renames of a running
/// executable (such as `atomic_symlink_swap` renaming `builds/shared-server/rayu.exe`
/// aside to `.rayu-launcher-old-*.exe` during a Windows update).
pub fn current_process_image_path() -> Option<std::path::PathBuf> {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let handle = unsafe { GetCurrentProcess() };
    query_process_image_path(handle)
}

/// Query the live on-disk image path for `pid`.
pub fn process_image_path(pid: u32) -> Option<std::path::PathBuf> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let path = query_process_image_path(handle);
    unsafe {
        CloseHandle(handle);
    }
    path
}

fn query_process_image_path(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Option<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

    let mut capacity = 1024usize;
    loop {
        let mut buf = vec![0u16; capacity];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
        if ok != 0 {
            return Some(std::path::PathBuf::from(OsString::from_wide(
                &buf[..len as usize],
            )));
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32)
            && capacity < 32_768
        {
            capacity *= 2;
            continue;
        }
        return None;
    }
}

fn classify_windows_open_error(code: Option<i32>) -> ProcessLiveness {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};

    match code {
        Some(code) if code == ERROR_INVALID_PARAMETER as i32 => ProcessLiveness::Exited,
        Some(code) if code == ERROR_ACCESS_DENIED as i32 => ProcessLiveness::Unknown,
        // Process queries can fail transiently (for example, during teardown).
        // Report unknown rather than falsely confirming a running process; the
        // caller decides whether unknown is conservative.
        Some(_) | None => ProcessLiveness::Unknown,
    }
}

fn filetime_to_system_time(
    filetime: windows_sys::Win32::Foundation::FILETIME,
) -> Option<SystemTime> {
    const WINDOWS_TO_UNIX_EPOCH_SECS: u64 = 11_644_473_600;
    const INTERVALS_PER_SECOND: u64 = 10_000_000;

    let intervals = (u64::from(filetime.dwHighDateTime) << 32) | u64::from(filetime.dwLowDateTime);
    let unix_intervals =
        intervals.checked_sub(WINDOWS_TO_UNIX_EPOCH_SECS.checked_mul(INTERVALS_PER_SECOND)?)?;
    let seconds = unix_intervals / INTERVALS_PER_SECOND;
    let nanos = (unix_intervals % INTERVALS_PER_SECOND) * 100;
    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::new(seconds, nanos as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_running_and_invalid_pid_is_exited() {
        let current = process_info(std::process::id());
        assert_eq!(current.liveness, ProcessLiveness::Running);
        assert!(current.start_time.is_some(), "creation time is available");
        assert_eq!(process_info(0).liveness, ProcessLiveness::Exited);
        assert_eq!(process_info(u32::MAX).liveness, ProcessLiveness::Exited);
        assert!(!is_process_running(0));
    }

    #[test]
    fn unknown_liveness_is_running_only_for_ownership_checks() {
        assert!(ProcessLiveness::Running.is_conservatively_running());
        assert!(ProcessLiveness::Unknown.is_conservatively_running());
        assert!(!ProcessLiveness::Exited.is_conservatively_running());
    }

    #[test]
    fn open_errors_distinguish_invalid_pid_from_access_denied() {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};

        assert_eq!(
            classify_windows_open_error(Some(ERROR_INVALID_PARAMETER as i32)),
            ProcessLiveness::Exited
        );
        assert_eq!(
            classify_windows_open_error(Some(ERROR_ACCESS_DENIED as i32)),
            ProcessLiveness::Unknown
        );
        assert_eq!(
            classify_windows_open_error(Some(5)),
            ProcessLiveness::Unknown
        );
        assert_eq!(classify_windows_open_error(None), ProcessLiveness::Unknown);
    }

    #[test]
    fn current_process_creation_time_is_not_in_the_future() {
        let started = process_info(std::process::id())
            .start_time
            .expect("process creation time");
        assert!(
            started <= SystemTime::now() + std::time::Duration::from_secs(1),
            "process creation time must not be in the future"
        );
    }

    #[test]
    fn exited_process_with_still_active_exit_code_is_reported_exited() {
        use std::process::{Command, Stdio};

        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", "259"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn exited child");
        let pid = child.id();
        let status = child.wait().expect("wait for child");
        assert_eq!(status.code(), Some(259));

        // `child` still holds the process handle, so the exited process
        // remains queryable while its exit code equals `STILL_ACTIVE`.
        assert_eq!(process_info(pid).liveness, ProcessLiveness::Exited);
        assert!(!is_process_running(pid));
    }

    #[test]
    fn current_process_image_path_matches_current_exe() {
        let queried = current_process_image_path().expect("current process image path");
        let expected = std::env::current_exe().expect("current_exe");
        assert_eq!(
            std::fs::canonicalize(&queried).expect("canonical queried"),
            std::fs::canonicalize(&expected).expect("canonical expected")
        );
    }

    #[test]
    fn process_image_path_tracks_renamed_running_executable() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        let dir = std::env::temp_dir().join(format!(
            "rayu-core-img-rename-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let orig = dir.join("rayu-probe.exe");
        let renamed = dir.join(".rayu-launcher-old-probe.exe");
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let ping_exe = std::path::PathBuf::from(system_root)
            .join("System32")
            .join("PING.EXE");
        std::fs::copy(&ping_exe, &orig).expect("copy probe executable");

        let mut child = Command::new(&orig)
            .args(["-n", "6", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn probe executable");
        let pid = child.id();

        let before = process_image_path(pid).expect("image path before rename");
        assert_eq!(
            std::fs::canonicalize(&before).expect("canonical before"),
            std::fs::canonicalize(&orig).expect("canonical orig")
        );

        std::fs::rename(&orig, &renamed).expect("rename running executable aside");

        let after = process_image_path(pid).expect("image path after rename");
        assert_eq!(
            std::fs::canonicalize(&after).expect("canonical after"),
            std::fs::canonicalize(&renamed).expect("canonical renamed"),
            "QueryFullProcessImageNameW must reflect rename-aside so server_has_newer_binary detects Windows channel updates"
        );

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
