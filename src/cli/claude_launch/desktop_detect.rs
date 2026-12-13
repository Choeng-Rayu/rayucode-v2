//! OS-level Claude Desktop discovery, launch, and graceful quit helpers.
//!
//! Covers classic Squirrel/Programs installs, Windows MSIX / Microsoft Store
//! packages (`WindowsApps` / `Get-StartApps` / `Get-AppxPackage`, launched via
//! `shell:AppsFolder\<AUMID>`), tray-minimized Windows processes, and macOS
//! Spotlight (`mdfind`) fallback when `Claude.app` lives outside `/Applications`.

use anyhow::{Context, Result, anyhow, bail};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::desktop_profile::Os;

pub(super) const DOWNLOAD_URL: &str = "https://claude.com/download";

/// A discovered Claude Desktop installation on macOS or Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DetectedApp {
    /// Traditional filesystem executable (`.exe` on Windows, `.app` on macOS).
    Executable(PathBuf),
    /// Windows MSIX / Store package launched through `shell:AppsFolder\<AUMID>`
    /// so WindowsApps folder ACLs never block `Start-Process`.
    WindowsAppx {
        app_user_model_id: String,
        install_location: Option<PathBuf>,
    },
}

impl DetectedApp {
    pub(super) fn display_target(&self) -> String {
        match self {
            Self::Executable(path) => path.display().to_string(),
            Self::WindowsAppx {
                app_user_model_id, ..
            } => format!("shell:AppsFolder\\{app_user_model_id}"),
        }
    }
}

pub(super) fn detect_app(os: Os, home: &Path) -> Result<DetectedApp> {
    find_app(os, home).ok_or_else(|| {
        anyhow!("Claude Desktop was not found. Install it from {DOWNLOAD_URL}, then re-run.")
    })
}

pub(super) fn find_app(os: Os, home: &Path) -> Option<DetectedApp> {
    let candidates = app_candidates(os, home);
    if let Some(found) = candidates.into_iter().find(|candidate| candidate.exists()) {
        return Some(DetectedApp::Executable(found));
    }
    match os {
        Os::Windows => detect_windows_appx().or_else(|| {
            // A running install whose files moved (including a tray-only
            // process) is still usable: ask Windows where its binary lives.
            running_app_path().map(DetectedApp::Executable)
        }),
        Os::Mac => detect_macos_spotlight_app()
            .filter(|path| path.exists())
            .map(DetectedApp::Executable),
        Os::Linux => None,
    }
}

pub(super) fn app_candidates(os: Os, home: &Path) -> Vec<PathBuf> {
    match os {
        Os::Mac => vec![
            PathBuf::from("/Applications/Claude.app"),
            home.join("Applications").join("Claude.app"),
        ],
        Os::Windows => {
            let local = crate::claude_bridge::local_app_data(home);
            let program_files = windows_program_files_roots();
            let refs: Vec<&Path> = program_files.iter().map(PathBuf::as_path).collect();
            windows_app_candidates_at(&local, &refs)
        }
        Os::Linux => Vec::new(),
    }
}

fn windows_program_files_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(value) = std::env::var_os(key)
            && !value.is_empty()
        {
            roots.push(PathBuf::from(value));
        }
    }
    roots
}

pub(super) fn windows_app_candidates_at(local: &Path, program_files: &[&Path]) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = [
        local.join("Programs").join("Claude"),
        local.join("Programs").join("Claude Desktop"),
        local.join("Claude"),
        local.join("Claude Nest"),
        local.join("Claude Desktop"),
        local.join("AnthropicClaude"),
    ]
    .into_iter()
    .map(|dir| dir.join("Claude.exe"))
    .collect();

    // Squirrel-style installs nest the executable under a versioned `app-*`
    // directory; sort newest version first so upgrades never pick an old build.
    for base in [
        local.join("AnthropicClaude"),
        local.join("Claude"),
        local.join("Programs").join("Claude"),
        local.join("Programs").join("Claude Desktop"),
    ] {
        candidates.extend(versioned_app_dirs(&base));
    }

    // MSIX app execution alias exposed in `%LOCALAPPDATA%\Microsoft\WindowsApps`.
    let windows_apps = local.join("Microsoft").join("WindowsApps");
    candidates.push(windows_apps.join("Claude.exe"));

    // Machine-wide Program Files installs (direct or versioned `app-*`).
    for root in program_files {
        candidates.push(root.join("Claude").join("Claude.exe"));
        candidates.extend(versioned_app_dirs(&root.join("Claude")));
        candidates.push(root.join("Claude Desktop").join("Claude.exe"));
        candidates.push(root.join("AnthropicClaude").join("Claude.exe"));
    }

    dedupe_paths(candidates)
}

fn versioned_app_dirs(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with("app-")
                .then(|| (name, entry.path().join("Claude.exe")))
        })
        .collect();
    dirs.sort_by(|(a, _), (b, _)| compare_app_version_desc(a, b));
    dirs.into_iter().map(|(_, path)| path).collect()
}

fn compare_app_version_desc(a: &str, b: &str) -> Ordering {
    let parse_parts = |name: &str| -> Vec<u64> {
        name.trim_start_matches("app-")
            .split(|ch: char| !ch.is_ascii_digit())
            .filter(|seg| !seg.is_empty())
            .flat_map(|seg| seg.parse::<u64>())
            .collect()
    };
    parse_parts(b).cmp(&parse_parts(a)).then_with(|| b.cmp(a))
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.to_string_lossy().to_ascii_lowercase()))
        .collect()
}

/// Parse PowerShell MSIX / Store discovery output (`<AUMID>[\t<InstallLocation>]`).
pub(super) fn parse_windows_appx_output(stdout: &str) -> Option<DetectedApp> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, '\t');
        let aumid = parts.next().map(str::trim).unwrap_or("");
        if !is_safe_claude_aumid(aumid) {
            continue;
        }
        let install_location = parts
            .next()
            .map(str::trim)
            .filter(|loc| !loc.is_empty())
            .map(PathBuf::from);
        return Some(DetectedApp::WindowsAppx {
            app_user_model_id: aumid.to_string(),
            install_location,
        });
    }
    None
}

fn is_safe_claude_aumid(aumid: &str) -> bool {
    let Some((family, app_id)) = aumid.split_once('!') else {
        return false;
    };
    if family.is_empty() || app_id.is_empty() || app_id.contains('!') {
        return false;
    }
    if !crate::claude_bridge::is_windows_msix_claude_family(family) {
        return false;
    }
    aumid
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '!'))
}

/// Parse `mdfind` output for Claude Desktop's `.app` bundle path on macOS.
pub(super) fn parse_mdfind_output(stdout: &str) -> Option<PathBuf> {
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.ends_with(".app"))
        .map(PathBuf::from)
}

pub(super) fn windows_open_script(app: &DetectedApp) -> String {
    match app {
        DetectedApp::Executable(path) => {
            format!("Start-Process -FilePath {}", quote_powershell_path(path))
        }
        DetectedApp::WindowsAppx {
            app_user_model_id, ..
        } => {
            let target = format!("shell:AppsFolder\\{app_user_model_id}");
            format!(
                "Start-Process -FilePath 'explorer.exe' -ArgumentList {}",
                quote_powershell_str(&target)
            )
        }
    }
}

/// PowerShell filter selecting only **Claude Desktop** processes (windowed or
/// tray-minimized) while excluding **Claude Code CLI** (`claude.exe` under
/// `.local\bin`, `.claude\local`, `npm`, `scoop`, `winget\links`, etc.).
const WINDOWS_DESKTOP_PROCS_EXPR: &str = concat!(
    "Get-Process claude -ErrorAction SilentlyContinue | Where-Object { ",
    "$p = $_.Path; ",
    "$isCli = $p -and ($p -match '(?i)(\\\\.local\\\\bin\\\\|\\\\.claude\\\\local\\\\|\\\\npm\\\\|\\\\nodejs\\\\|\\\\scoop\\\\|\\\\winget\\\\links\\\\|\\\\cargo\\\\bin\\\\)'); ",
    "$isDesktopPath = $p -and ($p -match '(?i)(\\\\WindowsApps\\\\|\\\\AnthropicClaude\\\\|\\\\Programs\\\\Claude|\\\\Claude Desktop\\\\|\\\\Claude Nest\\\\|\\\\Claude\\\\app-|\\\\Claude\\\\Claude\\.exe$)'); ",
    "(-not $isCli) -and ($_.MainWindowHandle -ne 0 -or $isDesktopPath) ",
    "}"
);

/// Pure Rust counterpart to [`WINDOWS_DESKTOP_PROCS_EXPR`]: returns `true` for
/// Claude Desktop executable paths and `false` for Claude Code CLI paths.
pub(super) fn is_claude_desktop_executable_path(path: &Path) -> bool {
    let lower = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    for cli_marker in [
        "\\.local\\bin\\",
        "\\.claude\\local\\",
        "\\npm\\",
        "\\nodejs\\",
        "\\scoop\\",
        "\\winget\\links\\",
        "\\cargo\\bin\\",
    ] {
        if lower.contains(cli_marker) {
            return false;
        }
    }
    lower.contains("\\windowsapps\\")
        || lower.contains("\\anthropicclaude\\")
        || lower.contains("\\programs\\claude")
        || lower.contains("\\claude desktop\\")
        || lower.contains("\\claude nest\\")
        || lower.contains("\\claude\\app-")
        || lower.ends_with("\\claude\\claude.exe")
}

pub(super) fn app_is_running() -> Result<bool> {
    match Os::current() {
        Os::Mac => {
            // Claude runs its binary out of the .app bundle. pgrep exits 1 when
            // nothing matches and any other failure is a real error, not "not
            // running".
            let status = std::process::Command::new("pgrep")
                .args(["-f", "Claude.app/Contents/MacOS/Claude"])
                .status()
                .context("run pgrep")?;
            match status.code() {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                _ => bail!("pgrep exited with {status}"),
            }
        }
        Os::Windows => {
            let script = format!("({WINDOWS_DESKTOP_PROCS_EXPR} | Select-Object -First 1).Id");
            let output = powershell(&script)
                .output()
                .context("query claude processes")?;
            Ok(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
        }
        Os::Linux => Ok(false),
    }
}

fn detect_windows_appx() -> Option<DetectedApp> {
    if Os::current() != Os::Windows {
        return None;
    }
    let script = concat!(
        "$app = Get-StartApps -ErrorAction SilentlyContinue | ",
        "Where-Object { $_.AppID -like 'Claude_*!*' -or $_.AppID -like 'ClaudeNest_*!*' -or $_.AppID -like 'AnthropicClaude*!*' -or $_.AppID -like 'Anthropic.Claude*!*' } | ",
        "Select-Object -First 1; ",
        "if ($app) { Write-Output $app.AppID; exit 0 }; ",
        "$pkg = Get-AppxPackage -Name '*Claude*' -ErrorAction SilentlyContinue | ",
        "Where-Object { $_.PackageFamilyName -like 'Claude_*' -or $_.PackageFamilyName -like 'ClaudeNest_*' -or $_.PackageFamilyName -like 'AnthropicClaude*' -or $_.PackageFamilyName -like 'Anthropic.Claude*' } | ",
        "Select-Object -First 1; ",
        "if ($pkg) { ",
        "$appId = 'Claude'; ",
        "$manifest = Join-Path $pkg.InstallLocation 'AppxManifest.xml'; ",
        "if (Test-Path $manifest) { ",
        "try { [xml]$xml = Get-Content -Raw $manifest; $id = $xml.Package.Applications.Application | Select-Object -First 1 -ExpandProperty Id; if ($id) { $appId = $id } } catch {} ",
        "}; ",
        "Write-Output ($pkg.PackageFamilyName + '!' + $appId + \"`t\" + $pkg.InstallLocation) ",
        "}"
    );
    let output = match powershell(script).output() {
        Ok(output) => output,
        Err(_) => return None,
    };
    parse_windows_appx_output(&String::from_utf8_lossy(&output.stdout))
}

fn detect_macos_spotlight_app() -> Option<PathBuf> {
    if Os::current() != Os::Mac {
        return None;
    }
    let output = match std::process::Command::new("mdfind")
        .arg("kMDItemCFBundleIdentifier == 'com.anthropic.claudefordesktop'")
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return None,
    };
    parse_mdfind_output(&String::from_utf8_lossy(&output.stdout))
}

fn running_app_path() -> Option<PathBuf> {
    if Os::current() != Os::Windows {
        return None;
    }
    let script = format!(
        "({WINDOWS_DESKTOP_PROCS_EXPR} | Where-Object {{ $_.Path }} | Select-Object -First 1 -ExpandProperty Path)"
    );
    let output = match powershell(&script).output() {
        Ok(output) => output,
        Err(_) => return None,
    };
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let candidate = (!path.is_empty()).then(|| PathBuf::from(path))?;
    is_claude_desktop_executable_path(&candidate).then_some(candidate)
}

pub(super) fn open_app(app: &DetectedApp) -> Result<()> {
    match Os::current() {
        Os::Mac => {
            let DetectedApp::Executable(path) = app else {
                bail!("unexpected Windows package target on macOS");
            };
            let status = std::process::Command::new("/usr/bin/open")
                .arg(path)
                .status()
                .context("run /usr/bin/open")?;
            if status.success() {
                Ok(())
            } else {
                bail!("/usr/bin/open exited with {status}")
            }
        }
        Os::Windows => {
            let script = windows_open_script(app);
            let status = powershell(&script)
                .status()
                .context("start Claude Desktop")?;
            if status.success() {
                Ok(())
            } else {
                bail!("Start-Process exited with {status}")
            }
        }
        Os::Linux => bail!("Claude Desktop is only available on macOS and Windows"),
    }
}

pub(super) fn quit_app() -> Result<()> {
    match Os::current() {
        Os::Mac => {
            let status = std::process::Command::new("osascript")
                .args(["-e", r#"tell application "Claude" to quit"#])
                .status()
                .context("run osascript")?;
            if status.success() {
                Ok(())
            } else {
                bail!("osascript exited with {status}")
            }
        }
        Os::Windows => {
            // Ask windowed Desktop instances to close cleanly first; if Claude
            // Desktop was minimized to the tray (MainWindowHandle == 0), stop
            // only Desktop processes — never touch Claude Code CLI (`claude.exe`).
            let script = format!(
                "$procs = {WINDOWS_DESKTOP_PROCS_EXPR}; \
                 $windowed = $procs | Where-Object {{ $_.MainWindowHandle -ne 0 }}; \
                 if ($windowed) {{ $windowed | ForEach-Object {{ [void]$_.CloseMainWindow() }}; Start-Sleep -Milliseconds 750 }}; \
                 $remaining = {WINDOWS_DESKTOP_PROCS_EXPR}; \
                 if ($remaining -and -not ($remaining | Where-Object {{ $_.MainWindowHandle -ne 0 }})) {{ \
                     $remaining | Stop-Process -ErrorAction SilentlyContinue \
                 }}"
            );
            let status = powershell(&script)
                .status()
                .context("close Claude Desktop")?;
            if status.success() {
                Ok(())
            } else {
                bail!("close Claude Desktop exited with {status}")
            }
        }
        Os::Linux => Ok(()),
    }
}

fn powershell(script: &str) -> std::process::Command {
    let mut command = std::process::Command::new("powershell.exe");
    command.args(["-NoProfile", "-Command", script]);
    command
}

/// PowerShell single-quoted strings are literal except for `'`, which doubles.
pub(super) fn quote_powershell_path(path: &Path) -> String {
    quote_powershell_str(&path.to_string_lossy())
}

pub(super) fn quote_powershell_str(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}
