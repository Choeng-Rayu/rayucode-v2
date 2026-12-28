use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
mod macos_power {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_void};

    type CFStringRef = *const c_void;
    type IOPMAssertionID = u32;
    type IOReturn = i32;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
    const K_IO_RETURN_SUCCESS: IOReturn = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            assertion_type: CFStringRef,
            assertion_level: u32,
            assertion_name: CFStringRef,
            assertion_id: *mut IOPMAssertionID,
        ) -> IOReturn;
        fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
    }

    fn cf_string(value: &str) -> Option<CFStringRef> {
        let c_string = CString::new(value).ok()?;
        let cf = unsafe {
            CFStringCreateWithCString(
                std::ptr::null(),
                c_string.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        (!cf.is_null()).then_some(cf)
    }

    pub struct PowerAssertion {
        id: Option<IOPMAssertionID>,
    }

    impl PowerAssertion {
        pub fn prevent_user_idle_system_sleep(reason: &str) -> Self {
            let Some(assertion_type) = cf_string("PreventUserIdleSystemSleep") else {
                return Self { id: None };
            };
            let Some(assertion_name) = cf_string(reason) else {
                unsafe { CFRelease(assertion_type) };
                return Self { id: None };
            };

            let mut id = 0;
            let result = unsafe {
                IOPMAssertionCreateWithName(
                    assertion_type,
                    K_IOPM_ASSERTION_LEVEL_ON,
                    assertion_name,
                    &mut id,
                )
            };
            unsafe {
                CFRelease(assertion_type);
                CFRelease(assertion_name);
            }

            if result == K_IO_RETURN_SUCCESS {
                crate::logging::info(&format!(
                    "Created macOS sleep-prevention assertion while streaming (id={id})"
                ));
                Self { id: Some(id) }
            } else {
                crate::logging::warn(&format!(
                    "Failed to create macOS sleep-prevention assertion while streaming: IOReturn={result}"
                ));
                Self { id: None }
            }
        }

        #[cfg(test)]
        pub fn is_active(&self) -> bool {
            self.id.is_some()
        }
    }

    impl Drop for PowerAssertion {
        fn drop(&mut self) {
            if let Some(id) = self.id.take() {
                let result = unsafe { IOPMAssertionRelease(id) };
                if result != K_IO_RETURN_SUCCESS {
                    crate::logging::warn(&format!(
                        "Failed to release macOS sleep-prevention assertion id={id}: IOReturn={result}"
                    ));
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod macos_power {
    pub struct PowerAssertion;

    impl PowerAssertion {
        pub fn prevent_user_idle_system_sleep(_reason: &str) -> Self {
            Self
        }

        #[cfg(test)]
        pub fn is_active(&self) -> bool {
            false
        }
    }
}

pub use macos_power::PowerAssertion;

#[cfg(any(unix, test))]
fn desired_nofile_soft_limit(current: u64, hard: u64, minimum: u64) -> Option<u64> {
    let desired = current.max(minimum).min(hard);
    (desired > current).then_some(desired)
}

/// Create a symlink (Unix) or copy the file (Windows).
///
/// On Windows, symlinks require elevated privileges or Developer Mode,
/// so we fall back to copying.
pub fn symlink_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        if src.is_dir() {
            std::os::windows::fs::symlink_dir(src, dst).or_else(|_| copy_dir_recursive(src, dst))
        } else {
            std::os::windows::fs::symlink_file(src, dst)
                .or_else(|_| std::fs::copy(src, dst).map(|_| ()))
        }
    }
}

#[cfg(windows)]
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

pub use rayucode_core::fs::{set_directory_permissions_owner_only, set_permissions_owner_only};

/// Set file permissions to owner read/write/execute (0o755).
/// No-op on Windows (executability is determined by file extension).
pub fn set_permissions_executable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(path, perms)
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

/// Best-effort increase of the current process soft `RLIMIT_NOFILE` on Unix.
///
/// This helps rayu survive short-lived reload/connect spikes even when it was
/// launched from a shell with a conservative `ulimit -n` like 1024.
pub fn raise_nofile_limit_best_effort(minimum_soft_limit: u64) {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            crate::logging::warn(&format!(
                "Failed to read RLIMIT_NOFILE: {}",
                std::io::Error::last_os_error()
            ));
            return;
        }

        // `rlim_cur`/`rlim_max` are `u64` on Linux/macOS but `i64` on some
        // platforms (e.g. FreeBSD), so cast explicitly to keep builds portable.
        // The cast is a no-op (and clippy-flagged) where the field is already
        // `u64`, hence the allow.
        #[allow(clippy::unnecessary_cast)]
        let current: u64 = limit.rlim_cur as u64;
        #[allow(clippy::unnecessary_cast)]
        let hard: u64 = limit.rlim_max as u64;
        let Some(desired) = desired_nofile_soft_limit(current, hard, minimum_soft_limit) else {
            return;
        };

        let updated = libc::rlimit {
            rlim_cur: desired as libc::rlim_t,
            rlim_max: limit.rlim_max,
        };
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &updated) } == 0 {
            crate::logging::info(&format!(
                "Raised RLIMIT_NOFILE soft limit from {} to {} (hard={})",
                current, desired, hard
            ));
        } else {
            crate::logging::warn(&format!(
                "Failed to raise RLIMIT_NOFILE from {} toward {} (hard={}): {}",
                current,
                desired,
                hard,
                std::io::Error::last_os_error()
            ));
        }
    }

    #[cfg(not(unix))]
    {
        let _ = minimum_soft_limit;
    }
}

/// Check if a process is running by PID.
///
/// On Unix, uses `kill(pid, 0)` to check without sending a signal. Linux also
/// excludes unreaped zombies, which still have a PID but cannot serve work.
/// On Windows, uses OpenProcess to query the process; an access-denied query
/// still reports false here, preserving existing lifecycle behavior. Ownership
/// records in storage use the conservative shared liveness API instead.
pub fn is_process_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let result = unsafe { libc::kill(pid as i32, 0) };
        if result == 0 {
            #[cfg(target_os = "linux")]
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                && let Some((_, fields)) = stat.rsplit_once(')')
                && matches!(fields.split_whitespace().next(), Some("Z" | "X" | "x"))
            {
                return false;
            }
            return true;
        }
        let err = std::io::Error::last_os_error();
        !matches!(err.raw_os_error(), Some(code) if code == libc::ESRCH)
    }
    #[cfg(windows)]
    {
        rayucode_core::process::is_process_running(pid)
    }
}

/// Send a signal to an entire detached process group/session led by `pid`.
///
/// On Unix, detached tasks are spawned with `setsid()`, so the leader PID is
/// also the process-group/session ID. Signaling `-pid` reaches the full tree.
pub fn signal_detached_process_group(pid: u32, signal: i32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(-(pid as i32), signal) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(windows)]
    {
        let _ = signal;
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            CREATE_NO_WINDOW, OpenProcess, PROCESS_TERMINATE, TerminateProcess,
        };

        // Detached commands commonly run through cmd.exe or PowerShell. Killing
        // only that shell leaves compilers, test runners, and other descendants
        // alive. taskkill's /T flag walks the Windows process tree. Keep the
        // direct Win32 termination below as a fallback if taskkill is missing or
        // the tree operation fails.
        let tree_status = std::process::Command::new("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if tree_status.is_ok_and(|status| status.success()) {
            return Ok(());
        }
        // taskkill can report failure when a descendant exits while it walks the
        // tree, even though it successfully terminated the leader and remaining
        // descendants. Avoid turning that benign race into a misleading access
        // denied error from the direct-handle fallback.
        for _ in 0..20 {
            if !is_process_running(pid) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let ok = TerminateProcess(handle, 1);
            CloseHandle(handle);
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }
}

/// Best-effort non-blocking reap for a child process owned by the current process.
///
/// Returns:
/// - `Ok(Some(exit_code))` if the child exited and was reaped now
/// - `Ok(None)` if it is still running or is not our child
pub fn try_reap_child_process(pid: u32) -> std::io::Result<Option<i32>> {
    #[cfg(unix)]
    {
        let mut status = 0;
        let rc = unsafe { libc::waitpid(pid as i32, &mut status, libc::WNOHANG) };
        if rc == 0 {
            return Ok(None);
        }
        if rc == -1 {
            let err = std::io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(code) if code == libc::ECHILD) {
                return Ok(None);
            }
            return Err(err);
        }

        if libc::WIFEXITED(status) {
            Ok(Some(libc::WEXITSTATUS(status)))
        } else if libc::WIFSIGNALED(status) {
            Ok(Some(128 + libc::WTERMSIG(status)))
        } else {
            Ok(Some(-1))
        }
    }
    #[cfg(windows)]
    {
        let _ = pid;
        Ok(None)
    }
}

/// Atomically swap a symlink by creating a temp symlink and renaming.
///
/// On Unix: creates temp symlink, then renames over target (atomic).
/// On Windows: removes target, copies source (not atomic, but best effort).
pub fn atomic_symlink_swap(src: &Path, dst: &Path, temp: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(temp);
        std::os::unix::fs::symlink(src, temp)?;
        std::fs::rename(temp, dst)?;
    }
    #[cfg(windows)]
    {
        let _ = std::fs::remove_file(temp);
        let _ = std::fs::remove_file(dst);
        std::fs::copy(src, dst).map(|_| ())?;
    }
    Ok(())
}

/// Spawn a process detached from the current client session.
///
/// This is used for launching new terminal windows (for `/resume`, `/split`,
/// crash restore, etc.) so the new client survives if the invoking rayu
/// process exits or its terminal closes.
pub fn spawn_detached(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    cmd.spawn()
}

/// True when this process has no console of its own, so any console-subsystem
/// child it spawns would allocate a brand-new (visible) console window.
///
/// GUI hosts launch the engine hidden: VS Code spawns `rayu api-bridge` with
/// `windowsHide` (CREATE_NO_WINDOW gives a windowless console) and Desktop
/// spawns it DETACHED_PROCESS (no console at all). A plain child spawn from
/// such a process pops a Windows Terminal tab titled with the daemon's
/// `rayu:s:<name>` process title. Interactive terminals always have a console.
pub fn process_has_no_console() -> bool {
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::System::Console::GetConsoleWindow().is_null() }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Spawn a child that keeps sharing our console when we have one, but never
/// allocates a new visible console when we do not.
///
/// GUI hosts launch the engine hidden (VS Code `windowsHide`, Desktop
/// `DETACHED_PROCESS`), so a plain spawn from such a process pops a Windows
/// Terminal tab titled with the daemon's `rayu:s:<name>` process title — on
/// every launch and on every reload exec into a freshly downloaded binary.
/// `CREATE_NO_WINDOW` gives the child a hidden console its own children
/// inherit; an interactive caller keeps the plain spawn so its replacement
/// inherits the same console and stdio.
pub fn spawn_without_new_console_window(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    if process_has_no_console() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    cmd.spawn()
}

/// Spawn a fire-and-forget child that must never flash a console window.
///
/// Why not [`spawn_detached`]: `DETACHED_PROCESS` leaves the child with no console at
/// all, so the first console-subsystem grandchild it starts — a `curl.exe` inside a
/// hook script, say — allocates a brand new console for itself, which Windows Terminal
/// surfaces as a tab. `CREATE_NO_WINDOW` instead gives the child a console that has no
/// window, and descendants inherit it, so the whole subtree stays invisible.
///
/// The two flags cannot be combined: `CREATE_NO_WINDOW` is documented as ignored when
/// `DETACHED_PROCESS` is also specified, which is why this is a separate entry point
/// rather than an extra flag on `spawn_detached`.
pub fn spawn_detached_without_console_window(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    #[cfg(unix)]
    {
        // Same session detachment as `spawn_detached`; consoles are a Windows concept.
        spawn_detached(cmd)
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        cmd.spawn()
    }
}

/// Lets a command of an agent, and all that it starts, step back behind the windows the
/// user works in. Several agents can build and test at once on all cores. While nobody
/// else needs the processor, the command is as fast as before.
pub fn step_back(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        const NICE: libc::c_int = 10;
        // SAFETY: one system call, allowed between fork and exec. If it fails, only the
        // priority stays as it was.
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, NICE);
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
}

/// Everything else on the computer goes before this thread, until the thread ends. It is
/// for work that nobody waits for, so it needs a thread of its own.
pub fn let_others_go_first() {
    // SAFETY: these calls only change the calling thread, and need no memory of ours.
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0);
    }
    #[cfg(target_os = "linux")]
    unsafe {
        const IOPRIO_WHO_PROCESS: libc::c_int = 1;
        const IOPRIO_IDLE: libc::c_int = 3 << 13;
        // For Linux, "this process" is this thread.
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, IOPRIO_IDLE);
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// Reap a detached child without blocking the caller.
pub fn reap_detached(child: std::process::Child) {
    #[cfg(unix)]
    {
        let mut child = child;
        let _ = std::thread::Builder::new()
            .name("rayu-detached-child".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
    }

    #[cfg(windows)]
    {
        // Closing the process handle is sufficient on Windows. Unlike Unix,
        // the child does not need to be waited on to avoid a zombie process.
        drop(child);
    }
}

#[cfg(unix)]
fn exec_replace_unix(cmd: &mut std::process::Command) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec();
    crate::logging::error(&format!(
        "replace_process failed: {} ({})",
        err,
        crate::util::process_fd_diagnostic_snapshot()
    ));
    err
}

#[cfg(windows)]
unsafe extern "system" fn ignore_console_ctrl_while_waiting(ctrl_type: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    if ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT {
        1
    } else {
        0
    }
}

/// Temporarily ignore `CTRL_C_EVENT` and `CTRL_BREAK_EVENT` in the parent
/// wrapper while waiting for a foreground replacement child process on Windows.
///
/// Without this guard, Ctrl+C delivered to the shared console process group
/// kills the waiting parent immediately, returning control to PowerShell /
/// `cmd.exe` while the replacement child is still running in the same console.
/// Note: registering a handler function (not `None`) is NOT inherited by child
/// processes, so the replacement child receives normal Ctrl+C handling.
#[cfg(windows)]
struct ConsoleCtrlIgnoreGuard {
    installed: bool,
}

#[cfg(windows)]
impl ConsoleCtrlIgnoreGuard {
    fn install() -> Self {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        let installed =
            unsafe { SetConsoleCtrlHandler(Some(ignore_console_ctrl_while_waiting), 1) != 0 };
        Self { installed }
    }
}

#[cfg(windows)]
impl Drop for ConsoleCtrlIgnoreGuard {
    fn drop(&mut self) {
        if self.installed {
            use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
            unsafe {
                let _ = SetConsoleCtrlHandler(Some(ignore_console_ctrl_while_waiting), 0);
            }
        }
    }
}

/// Env var a Windows replacement wrapper sets on its child: where the child
/// writes its own replacement command instead of wrapping it again.
const REPLACE_HANDOFF_ENV: &str = "RAYU_WINDOWS_REPLACE_HANDOFF";
/// Exit code a replacement uses to say "start the command in the handoff
/// file for me" (ASCII "RY").
#[cfg_attr(not(windows), allow(dead_code))]
const REPLACE_HANDOFF_EXIT_CODE: i32 = 0x5259;

#[cfg_attr(not(windows), allow(dead_code))]
static REPLACE_HANDOFF_PATH: std::sync::OnceLock<Option<std::path::PathBuf>> =
    std::sync::OnceLock::new();

/// Call once at process start. Reads the handoff path set by a waiting
/// replacement wrapper and removes it from the environment, so processes this
/// one spawns (tools, shells, another `rayu`) never see it.
pub fn take_replace_handoff_env() {
    REPLACE_HANDOFF_PATH.get_or_init(|| {
        let path = std::env::var_os(REPLACE_HANDOFF_ENV).map(std::path::PathBuf::from);
        if path.is_some() {
            // SAFETY: called at startup before other threads read the env.
            unsafe { std::env::remove_var(REPLACE_HANDOFF_ENV) };
        }
        path
    });
}

/// A replacement command in a portable, serializable form.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct ReplacementCommand {
    program: String,
    args: Vec<String>,
    /// Explicit env changes: `None` removes the variable.
    envs: Vec<(String, Option<String>)>,
    cwd: Option<String>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ReplacementCommand {
    fn from_command(cmd: &std::process::Command) -> Self {
        let lossy = |s: &std::ffi::OsStr| s.to_string_lossy().into_owned();
        Self {
            program: lossy(cmd.get_program()),
            args: cmd.get_args().map(lossy).collect(),
            envs: cmd
                .get_envs()
                .map(|(key, value)| (lossy(key), value.map(lossy)))
                .collect(),
            cwd: cmd
                .get_current_dir()
                .map(|dir| dir.to_string_lossy().into_owned()),
        }
    }

    fn to_command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args);
        for (key, value) in &self.envs {
            match value {
                Some(value) => {
                    cmd.env(key, value);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        cmd
    }
}

/// Windows has no in-place exec, so the first process that replaces itself
/// stays as a small waiting wrapper that owns the console. A replacement that
/// later wants to be replaced again used to wrap again too, so every reload,
/// update or hibernate added another waiting process (each holding its memory
/// and the old binary). Now a replacement hands its next command back to the
/// one root wrapper through a file and exits; the wrapper starts it and keeps
/// waiting. At most one wrapper ever waits.
#[cfg(windows)]
fn run_foreground_replacement_process(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::ExitStatus> {
    if let Some(Some(handoff)) = REPLACE_HANDOFF_PATH.get() {
        let next = ReplacementCommand::from_command(cmd);
        let json = serde_json::to_vec(&next).map_err(std::io::Error::other)?;
        std::fs::write(handoff, json)?;
        std::process::exit(REPLACE_HANDOFF_EXIT_CODE);
    }
    let _ctrl_guard = ConsoleCtrlIgnoreGuard::install();
    let handoff = std::env::temp_dir().join(format!("rayu-replace-{}.json", std::process::id()));
    let mut next_cmd: Option<std::process::Command> = None;
    loop {
        let _ = std::fs::remove_file(&handoff);
        let current = next_cmd.as_mut().unwrap_or(&mut *cmd);
        current.env(REPLACE_HANDOFF_ENV, &handoff);
        let status = spawn_without_new_console_window(current)?.wait()?;
        if status.code() == Some(REPLACE_HANDOFF_EXIT_CODE)
            && let Ok(raw) = std::fs::read(&handoff)
            && let Ok(next) = serde_json::from_slice::<ReplacementCommand>(&raw)
        {
            next_cmd = Some(next.to_command());
            continue;
        }
        let _ = std::fs::remove_file(&handoff);
        return Ok(status);
    }
}

#[cfg(windows)]
fn spawn_background_replacement_process(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    spawn_detached_without_console_window(cmd)
}

/// Replace the current foreground process with a new command (exec on Unix).
///
/// On Unix, this calls `exec()` which replaces the process image in place and
/// never returns on success.
/// On Windows, there is no in-place `exec()`, so exiting immediately after
/// spawning a console-sharing child causes PowerShell / `cmd.exe` to resume
/// and compete with the replacement TUI for the same console stdin/stdout.
/// Instead, we spawn the replacement sharing the console, ignore console
/// Ctrl+C/Ctrl+Break in the waiting wrapper so the child owns them, wait for
/// the replacement to exit, and exit with the child's exit code.
///
/// For detached background daemons (whose successor waits on `--wait-for-pid`
/// for the predecessor to exit), use [`replace_background_process`] instead.
///
/// Returns an error only if the operation fails. On success, this function
/// never returns.
pub fn replace_process(cmd: &mut std::process::Command) -> std::io::Error {
    #[cfg(unix)]
    {
        exec_replace_unix(cmd)
    }
    #[cfg(windows)]
    {
        match run_foreground_replacement_process(cmd) {
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(e) => e,
        }
    }
}

/// Replace a background daemon process with a new command (exec on Unix).
///
/// On Unix, this calls `exec()` which never returns on success.
/// On Windows, this spawns the replacement detached with a hidden console
/// (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`) and exits immediately so
/// the replacement daemon's `--wait-for-pid` handoff unblocks without
/// deadlocking or attaching to an interactive user console.
///
/// Returns an error only if the operation fails. On success, this function
/// never returns.
pub fn replace_background_process(cmd: &mut std::process::Command) -> std::io::Error {
    #[cfg(unix)]
    {
        exec_replace_unix(cmd)
    }
    #[cfg(windows)]
    {
        match spawn_background_replacement_process(cmd) {
            Ok(_child) => std::process::exit(0),
            Err(e) => e,
        }
    }
}

/// Prevent a Windows console-subsystem child from allocating a visible console
/// window when spawned from a daemon, GUI host, or background task. No-op on
/// non-Windows platforms.
pub fn apply_no_console_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Tokio equivalent of [`apply_no_console_window`].
pub fn apply_no_console_window_tokio(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Format a shell command string for `cmd.exe /D /S /C` using `raw_arg`.
///
/// With `/S`, `cmd.exe` unconditionally strips the outermost pair of double
/// quotes and executes the interior verbatim, preserving nested quotes,
/// spaces, pipes, and redirections without C-runtime argument escaping.
pub fn windows_cmd_shell_raw_arg(command: &str) -> String {
    format!("\"{command}\"")
}

/// Build a `std::process::Command` that runs `command` via `cmd.exe /D /S /C`
/// with raw argument passing while inheriting the caller's console.
///
/// Use this for interactive console programs (such as terminal editors invoked
/// via `.cmd` shims like `code.cmd --wait`) that need the user's console; use
/// [`build_windows_cmd_shell_std`] for background / non-interactive commands.
#[cfg(windows)]
pub fn build_windows_cmd_shell_interactive_std(command: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;

    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/D", "/S", "/C"])
        .raw_arg(windows_cmd_shell_raw_arg(command));
    cmd
}

/// Build a `std::process::Command` that runs `command` via `cmd.exe /D /S /C`
/// with a hidden console (`CREATE_NO_WINDOW`) and raw argument passing so
/// nested quotes reach child programs intact and AutoRun hooks are disabled.
#[cfg(windows)]
pub fn build_windows_cmd_shell_std(command: &str) -> std::process::Command {
    let mut cmd = build_windows_cmd_shell_interactive_std(command);
    apply_no_console_window(&mut cmd);
    cmd
}

/// Tokio equivalent of [`build_windows_cmd_shell_std`].
#[cfg(windows)]
pub fn build_windows_cmd_shell_tokio(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("cmd.exe");
    cmd.args(["/D", "/S", "/C"])
        .raw_arg(windows_cmd_shell_raw_arg(command));
    apply_no_console_window_tokio(&mut cmd);
    cmd
}

/// Format a `cmd.exe /D /S /C` `start "" <target> [url]` command line with
/// safe cmd-metacharacter quoting so URLs containing `&` or `%` are not
/// split or expanded by `cmd.exe`.
pub fn build_windows_start_command(target: &str, url: Option<&str>) -> std::io::Result<String> {
    let quoted_target = quote_windows_cmd_arg(target)?;
    match url {
        Some(url) => {
            let quoted_url = quote_windows_cmd_arg(url)?;
            Ok(format!("start \"\" {quoted_target} {quoted_url}"))
        }
        None => Ok(format!("start \"\" {quoted_target}")),
    }
}

/// Build a non-interactive `std::process::Command` that works transparently
/// for both native executables and Windows `.cmd`/`.bat` shims (such as
/// `gcloud`, `npx`, `npm`, `pnpm`), with `CREATE_NO_WINDOW` on Windows.
pub fn build_stdio_command_std(
    program: &str,
    args: &[String],
    working_dir: Option<&Path>,
    env: Option<&HashMap<String, String>>,
) -> std::io::Result<std::process::Command> {
    #[cfg(windows)]
    {
        let owned_env;
        let env_map = match env {
            Some(map) => map,
            None => {
                owned_env = std::env::vars().collect();
                &owned_env
            }
        };
        match resolve_windows_stdio_launch(program, args, working_dir, env_map)? {
            WindowsStdioLaunch::Direct { program, args } => {
                let mut cmd = std::process::Command::new(program);
                cmd.args(args);
                apply_no_console_window(&mut cmd);
                Ok(cmd)
            }
            WindowsStdioLaunch::CmdBatch { raw_command_line } => {
                Ok(build_windows_cmd_shell_std(&raw_command_line))
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (working_dir, env);
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        Ok(cmd)
    }
}

/// Build an interactive `std::process::Command` (such as `$EDITOR` / `$VISUAL`)
/// that resolves Windows `.cmd`/`.bat` shims (like `code.cmd --wait`) while
/// preserving console attachment so terminal editors keep interactive I/O.
pub fn build_interactive_command_std(
    program: &str,
    args: &[String],
    working_dir: Option<&Path>,
) -> std::io::Result<std::process::Command> {
    #[cfg(windows)]
    {
        let env_map: HashMap<String, String> = std::env::vars().collect();
        match resolve_windows_stdio_launch(program, args, working_dir, &env_map)? {
            WindowsStdioLaunch::Direct { program, args } => {
                let mut cmd = std::process::Command::new(program);
                cmd.args(args);
                Ok(cmd)
            }
            WindowsStdioLaunch::CmdBatch { raw_command_line } => {
                Ok(build_windows_cmd_shell_interactive_std(&raw_command_line))
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = working_dir;
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        Ok(cmd)
    }
}

/// Case-insensitive lookup in an environment map (Windows inherits `Path` or
/// `PATH`, `PATHEXT` or `PathExt`). Prefers an exact-key match when both exist.
pub fn env_value_case_insensitive<'a>(
    env: &'a HashMap<String, String>,
    target: &str,
) -> Option<&'a str> {
    if let Some(value) = env.get(target) {
        return Some(value.as_str());
    }
    env.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(target))
        .map(|(_, value)| value.as_str())
}

/// Split a Windows semicolon-delimited `PATH` string, stripping optional
/// surrounding double quotes from individual entries.
pub fn split_windows_path_env(path_var: &str) -> Vec<PathBuf> {
    path_var
        .split(';')
        .map(str::trim)
        .map(|entry| {
            entry
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .unwrap_or(entry)
                .trim()
        })
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// How to spawn a stdio subprocess (such as an MCP server) on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsStdioLaunch {
    /// Spawn directly via `CreateProcessW` (`.exe`, `.com`, or unresolved).
    Direct { program: PathBuf, args: Vec<String> },
    /// Spawn via `cmd.exe /D /S /C` with `raw_arg` (`.cmd` or `.bat` shim).
    CmdBatch { raw_command_line: String },
}

const DEFAULT_WINDOWS_PATHEXT: &[&str] = &[".COM", ".EXE", ".BAT", ".CMD"];

fn parse_windows_pathext(pathext: Option<&str>) -> Vec<String> {
    let parsed: Vec<String> = pathext
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            if entry.starts_with('.') {
                entry.to_string()
            } else {
                format!(".{entry}")
            }
        })
        .collect();
    if parsed.is_empty() {
        DEFAULT_WINDOWS_PATHEXT
            .iter()
            .map(|ext| (*ext).to_string())
            .collect()
    } else {
        parsed
    }
}

fn has_windows_path_component(program: &str) -> bool {
    program.contains('\\')
        || program.contains('/')
        || (program.len() >= 2
            && program.as_bytes()[0].is_ascii_alphabetic()
            && program.as_bytes()[1] == b':')
}

fn is_windows_absolute_path(path: &str) -> bool {
    path.starts_with("\\\\")
        || path.starts_with("//")
        || path.starts_with('/')
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && matches!(path.as_bytes()[2], b'\\' | b'/'))
}

fn ends_with_any_pathext(name: &str, pathext: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    pathext
        .iter()
        .any(|ext| lower.ends_with(&ext.to_ascii_lowercase()))
}

fn is_windows_batch_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn is_windows_batch_str(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

fn probe_with_ext_in_dir(dir: &Path, name: &str, ext: &str) -> Option<PathBuf> {
    let lower_ext = ext.to_ascii_lowercase();
    let lower_candidate = dir.join(format!("{name}{lower_ext}"));
    if lower_candidate.is_file() {
        return Some(lower_candidate);
    }
    if ext != lower_ext {
        let exact_candidate = dir.join(format!("{name}{ext}"));
        if exact_candidate.is_file() {
            return Some(exact_candidate);
        }
    }
    let upper_ext = ext.to_ascii_uppercase();
    if upper_ext != ext && upper_ext != lower_ext {
        let upper_candidate = dir.join(format!("{name}{upper_ext}"));
        if upper_candidate.is_file() {
            return Some(upper_candidate);
        }
    }
    None
}

fn probe_prefix_with_ext(probe_base: &Path, ext: &str) -> Option<String> {
    let base_os = probe_base.as_os_str();
    let lower_ext = ext.to_ascii_lowercase();
    let mut candidate = base_os.to_os_string();
    candidate.push(&lower_ext);
    if Path::new(&candidate).is_file() {
        return Some(lower_ext);
    }
    if ext != lower_ext {
        let mut exact_candidate = base_os.to_os_string();
        exact_candidate.push(ext);
        if Path::new(&exact_candidate).is_file() {
            return Some(ext.to_string());
        }
    }
    let upper_ext = ext.to_ascii_uppercase();
    if upper_ext != ext && upper_ext != lower_ext {
        let mut upper_candidate = base_os.to_os_string();
        upper_candidate.push(&upper_ext);
        if Path::new(&upper_candidate).is_file() {
            return Some(upper_ext);
        }
    }
    None
}

fn is_cmd_meta_char(ch: char) -> bool {
    matches!(
        ch,
        '&' | '|' | '<' | '>' | '(' | ')' | '^' | '%' | '!' | ';' | ',' | '=' | '\''
    )
}

fn is_cmd_operator_char(ch: char) -> bool {
    matches!(ch, '&' | '|' | '<' | '>' | '(' | ')' | '^' | '%')
}

/// Safely quote one argument for passing through `cmd.exe /D /S /C` to a
/// `.cmd`/`.bat` wrapper (such as `npx.cmd` or `uvx.cmd`) that forwards `%*`
/// to a native child parsed by `CommandLineToArgvW`.
///
/// Rejects `\r`, `\n`, `\0`, and ambiguous double-quote + cmd-operator
/// combinations (CVE-2024-24576 class) instead of permitting command injection.
pub fn quote_windows_cmd_arg(arg: &str) -> std::io::Result<String> {
    if arg.chars().any(|ch| matches!(ch, '\r' | '\n' | '\0')) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Windows batch arguments cannot contain CR, LF, or NUL",
        ));
    }
    if arg.is_empty() {
        return Ok("\"\"".to_string());
    }

    let quote_count = arg.chars().filter(|&ch| ch == '"').count();
    if quote_count > 0 {
        if quote_count % 2 != 0 || arg.chars().any(is_cmd_operator_char) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Windows batch argument contains quotes that cannot be safely escaped for cmd.exe",
            ));
        }
        let mut out = String::with_capacity(arg.len() + 4);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..(backslashes * 2 + 1) {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push('"');
                }
                _ => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
        return Ok(out);
    }

    let needs_quoting = arg
        .chars()
        .any(|ch| ch.is_ascii_whitespace() || is_cmd_meta_char(ch));
    if !needs_quoting {
        return Ok(arg.to_string());
    }

    // Wrap segments in double quotes so `& | < > ( ) ^ ; , = !` and spaces stay
    // literal across both `cmd.exe /C` and batch `%*` forwarding, stepping out
    // of quotes only around `%` (`^%`) so `cmd.exe /C` cannot expand `%VAR%`.
    let mut out = String::with_capacity(arg.len() + 4);
    let mut in_quote = false;
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '%' {
            if in_quote {
                for _ in 0..(backslashes * 2) {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('"');
                in_quote = false;
            }
            out.push_str("^%");
            continue;
        }
        if !in_quote {
            out.push('"');
            in_quote = true;
        }
        if ch == '\\' {
            backslashes += 1;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    if in_quote {
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
    }
    Ok(out)
}

fn build_windows_batch_launch(
    program: &str,
    args: &[String],
) -> std::io::Result<WindowsStdioLaunch> {
    if program
        .chars()
        .any(|ch| matches!(ch, '"' | '\r' | '\n' | '\0'))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Windows batch executable path contains unsupported characters",
        ));
    }
    let normalized = program.replace('/', "\\");
    let quoted_program = if normalized.contains('%') {
        quote_windows_cmd_arg(&normalized)?
    } else {
        format!("\"{normalized}\"")
    };
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quoted_program);
    for arg in args {
        parts.push(quote_windows_cmd_arg(arg)?);
    }
    Ok(WindowsStdioLaunch::CmdBatch {
        raw_command_line: parts.join(" "),
    })
}

/// Resolve a Windows stdio command (such as `npx`, `uvx`, `pnpm`, or an
/// explicit `.cmd`/`.bat` path) using `PATH` and `PATHEXT` from `env`.
///
/// `CreateProcessW` only auto-appends `.exe` and fails with `os error 2` or
/// `os error 193` (when hitting an extensionless POSIX bash shim next to
/// `npx.cmd`) for `.cmd`/`.bat` launchers. Resolving `PATHEXT` here lets
/// native `.exe` binaries run directly while wrapping `.cmd`/`.bat` shims in
/// `cmd.exe /D /S /C`.
pub fn resolve_windows_stdio_launch(
    program: &str,
    args: &[String],
    working_dir: Option<&Path>,
    env: &HashMap<String, String>,
) -> std::io::Result<WindowsStdioLaunch> {
    let path_dirs = env_value_case_insensitive(env, "PATH")
        .map(split_windows_path_env)
        .unwrap_or_default();
    let pathext = env_value_case_insensitive(env, "PATHEXT");
    resolve_windows_stdio_launch_in_dirs(program, args, working_dir, &path_dirs, pathext)
}

/// Deterministic inner helper for [`resolve_windows_stdio_launch`] that takes
/// explicit `path_dirs` and `pathext` so cross-platform tests can verify
/// Windows `.exe`/`.cmd`/`.bat` resolution on Linux and macOS.
pub fn resolve_windows_stdio_launch_in_dirs(
    program: &str,
    args: &[String],
    working_dir: Option<&Path>,
    path_dirs: &[PathBuf],
    pathext: Option<&str>,
) -> std::io::Result<WindowsStdioLaunch> {
    let pathext_entries = parse_windows_pathext(pathext);

    if has_windows_path_component(program) {
        if is_windows_batch_str(program) {
            return build_windows_batch_launch(program, args);
        }
        if ends_with_any_pathext(program, &pathext_entries) {
            return Ok(WindowsStdioLaunch::Direct {
                program: PathBuf::from(program),
                args: args.to_vec(),
            });
        }
        let probe_base = match working_dir {
            Some(dir) if !is_windows_absolute_path(program) => dir.join(program),
            _ => PathBuf::from(program),
        };
        for ext in &pathext_entries {
            if let Some(matched_ext) = probe_prefix_with_ext(&probe_base, ext) {
                let resolved = format!("{program}{matched_ext}");
                if is_windows_batch_str(&resolved) {
                    return build_windows_batch_launch(&resolved, args);
                }
                return Ok(WindowsStdioLaunch::Direct {
                    program: PathBuf::from(resolved),
                    args: args.to_vec(),
                });
            }
        }
        return Ok(WindowsStdioLaunch::Direct {
            program: PathBuf::from(program),
            args: args.to_vec(),
        });
    }

    if ends_with_any_pathext(program, &pathext_entries) {
        for dir in path_dirs {
            let candidate = dir.join(program);
            if candidate.is_file() {
                if is_windows_batch_path(&candidate) {
                    let display = candidate.to_string_lossy();
                    return build_windows_batch_launch(&display, args);
                }
                return Ok(WindowsStdioLaunch::Direct {
                    program: candidate,
                    args: args.to_vec(),
                });
            }
        }
        if is_windows_batch_str(program) {
            return build_windows_batch_launch(program, args);
        }
        return Ok(WindowsStdioLaunch::Direct {
            program: PathBuf::from(program),
            args: args.to_vec(),
        });
    }

    for dir in path_dirs {
        for ext in &pathext_entries {
            if let Some(candidate) = probe_with_ext_in_dir(dir, program, ext) {
                if is_windows_batch_path(&candidate) {
                    let display = candidate.to_string_lossy();
                    return build_windows_batch_launch(&display, args);
                }
                return Ok(WindowsStdioLaunch::Direct {
                    program: candidate,
                    args: args.to_vec(),
                });
            }
        }
    }

    Ok(WindowsStdioLaunch::Direct {
        program: PathBuf::from(program),
        args: args.to_vec(),
    })
}

#[cfg(test)]
#[path = "platform_tests.rs"]
mod platform_tests;

#[cfg(test)]
mod replacement_handoff_tests {
    use super::ReplacementCommand;

    /// The command a replacement hands back to the wrapper survives the round
    /// trip: program, args, env changes (including removals) and cwd.
    #[test]
    fn replacement_command_round_trips_through_the_handoff_file() {
        let mut cmd = std::process::Command::new("/opt/rayu/rayu");
        cmd.args(["--resume", "session_abc", "--no-update"])
            .env("RAYU_RESUMING", "1")
            .env_remove("RAYU_DEBUG")
            .current_dir("/tmp");
        let described = ReplacementCommand::from_command(&cmd);
        let json = serde_json::to_vec(&described).unwrap();
        let parsed: ReplacementCommand = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed, described);
        let rebuilt = parsed.to_command();
        assert_eq!(ReplacementCommand::from_command(&rebuilt), described);
    }
}
