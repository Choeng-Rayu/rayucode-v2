//! Shared Claude Desktop profile layout and bridge-routing probes.
//!
//! Keeps the single source of truth for Claude Desktop's managed profile ID,
//! Windows MSIX package family matching, and cross-OS profile paths (macOS
//! `Application Support`, Windows classic `%LOCALAPPDATA%` / `%APPDATA%`, and
//! Windows MSIX / Microsoft Store `LocalCache\Local` + `LocalCache\Roaming`) in
//! `rayucode-base`, shared across `/claude-desktop` setup playbooks, CLI
//! detection, and `--claude-app` profile writers.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value};

/// Managed deployment profile id. UUID-shaped because Claude Desktop keys its
/// profile library by it; fixed so repeated runs update one profile in place.
pub const DESKTOP_PROFILE_ID: &str = "00000000-0000-4000-8000-0000000072a4";

/// Display name Claude Desktop shows for the managed deployment.
pub const DESKTOP_PROFILE_NAME: &str = "Rayu";

/// Loopback port the Rayu Desktop bridge listens on by default.
pub const DEFAULT_DESKTOP_PORT: u16 = 7645;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopOs {
    Mac,
    Windows,
    Linux,
}

impl DesktopOs {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopThirdParty {
    pub desktop_config: PathBuf,
    pub meta: PathBuf,
    pub profile: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopTargets {
    pub normal_configs: Vec<PathBuf>,
    pub third_party: Vec<DesktopThirdParty>,
}

/// `%LOCALAPPDATA%`, falling back to `%USERPROFILE%\AppData\Local` and then
/// `<home>/AppData/Local`, matching where Claude Desktop installs and stores
/// profiles on Windows.
pub fn local_app_data(home: &Path) -> PathBuf {
    if let Some(value) = std::env::var_os("LOCALAPPDATA")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    if let Some(value) = std::env::var_os("USERPROFILE")
        && !value.is_empty()
    {
        return PathBuf::from(value).join("AppData").join("Local");
    }
    home.join("AppData").join("Local")
}

/// Whether `family` names an official Claude Desktop Windows MSIX / Store
/// package family (e.g. `Claude_pzs8sxrjxfjjc`, `ClaudeNest_*`,
/// `AnthropicClaude*`, or `Anthropic.Claude*`).
///
/// Shared between MSIX `LocalCache` discovery and `shell:AppsFolder\<AUMID>`
/// validation so both sides accept the exact same set of packages.
pub fn is_windows_msix_claude_family(family: &str) -> bool {
    let lower = family.to_ascii_lowercase();
    for prefix in [
        "claude_",
        "claudenest_",
        "anthropicclaude",
        "anthropic.claude",
    ] {
        if lower.starts_with(prefix) && lower.len() > prefix.len() {
            return true;
        }
    }
    false
}

/// Resolve every Claude Desktop profile file for `os` rooted at `home` (and
/// `localappdata` on Windows, covering classic `%LOCALAPPDATA%`, classic
/// `%APPDATA%` when present, and virtualized MSIX / Microsoft Store package
/// `LocalCache\Local` + `LocalCache\Roaming` trees when a Claude MSIX package
/// is installed).
pub fn desktop_targets_for(
    os: DesktopOs,
    home: &Path,
    localappdata: Option<&Path>,
) -> Result<DesktopTargets> {
    match os {
        DesktopOs::Mac => {
            let base = home.join("Library").join("Application Support");
            Ok(targets_from_roots(
                vec![base.join("Claude")],
                vec![base.join("Claude-3p")],
            ))
        }
        DesktopOs::Windows => {
            let local = localappdata.ok_or_else(|| {
                anyhow!(
                    "Claude Desktop profile directory could not be resolved: %LOCALAPPDATA% is not set"
                )
            })?;
            let mut normal_roots = vec![pick_existing(&[
                local.join("Claude"),
                local.join("Claude Nest"),
            ])];
            let mut third_party_roots = vec![pick_existing(&[
                local.join("Claude-3p"),
                local.join("Claude Nest-3p"),
            ])];

            // Classic Electron installs on Windows may also store
            // `claude_desktop_config.json` under `%APPDATA%\Claude`
            // (`AppData\Roaming\Claude`). When that sibling Roaming tree
            // already exists, update both normal and `-3p` Roaming targets too.
            if let Some(roaming) = sibling_roaming_app_data(local) {
                let roaming_normal =
                    pick_existing(&[roaming.join("Claude"), roaming.join("Claude Nest")]);
                let roaming_3p =
                    pick_existing(&[roaming.join("Claude-3p"), roaming.join("Claude Nest-3p")]);
                if roaming_normal.exists() || roaming_3p.exists() {
                    normal_roots.push(roaming_normal);
                    third_party_roots.push(roaming_3p);
                }
            }

            // MSIX / Microsoft Store installs virtualize AppData into
            // `%LOCALAPPDATA%\Packages\<Family>\LocalCache\{Local,Roaming}`.
            // Include BOTH `Local` and `Roaming` unconditionally whenever a
            // Claude MSIX package is installed so even brand-new first-run
            // Store installs pick up the profile on their first launch.
            for package_dir in windows_msix_claude_packages(local) {
                for sub in ["Local", "Roaming"] {
                    let cache = package_dir.join("LocalCache").join(sub);
                    normal_roots.push(pick_existing(&[
                        cache.join("Claude"),
                        cache.join("Claude Nest"),
                    ]));
                    third_party_roots.push(pick_existing(&[
                        cache.join("Claude-3p"),
                        cache.join("Claude Nest-3p"),
                    ]));
                }
            }

            Ok(targets_from_roots(
                dedupe_roots(normal_roots),
                dedupe_roots(third_party_roots),
            ))
        }
        DesktopOs::Linux => bail!("Claude Desktop is only available on macOS and Windows"),
    }
}

fn sibling_roaming_app_data(local: &Path) -> Option<PathBuf> {
    let leaf = local.file_name()?.to_str()?;
    if !leaf.eq_ignore_ascii_case("Local") {
        return None;
    }
    Some(local.parent()?.join("Roaming"))
}

fn windows_msix_claude_packages(local: &Path) -> Vec<PathBuf> {
    let packages_dir = local.join("Packages");
    let entries = match std::fs::read_dir(&packages_dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut matched: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_windows_msix_claude_family(&name) && entry.path().is_dir() {
            matched.push(entry.path());
        }
    }
    matched.sort();
    matched
}

fn pick_existing(candidates: &[PathBuf]) -> PathBuf {
    candidates
        .iter()
        .find(|candidate| candidate.exists())
        .unwrap_or(&candidates[0])
        .clone()
}

fn dedupe_roots(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.to_string_lossy().to_ascii_lowercase()))
        .collect()
}

fn targets_from_roots(
    normal_roots: Vec<PathBuf>,
    third_party_roots: Vec<PathBuf>,
) -> DesktopTargets {
    DesktopTargets {
        normal_configs: normal_roots
            .into_iter()
            .map(|root| root.join("claude_desktop_config.json"))
            .collect(),
        third_party: third_party_roots
            .into_iter()
            .map(|root| DesktopThirdParty {
                desktop_config: root.join("claude_desktop_config.json"),
                meta: root.join("configLibrary").join("_meta.json"),
                profile: root
                    .join("configLibrary")
                    .join(format!("{DESKTOP_PROFILE_ID}.json")),
            })
            .collect(),
    }
}

/// Parse `http://127.0.0.1:<port>` and return the port. Anything with a userinfo
/// section, path, query, fragment, other scheme, or another host is not our
/// bridge.
pub fn loopback_port(url: &str) -> Option<u16> {
    let rest = url.trim().strip_prefix("http://")?;
    if rest.contains(['@', '?', '#', '/']) {
        return None;
    }
    let (host, port) = rest.rsplit_once(':')?;
    if !host.eq_ignore_ascii_case("127.0.0.1") {
        return None;
    }
    let Ok(parsed) = port.parse::<u16>() else {
        return None;
    };
    Some(parsed)
}

/// Strip an optional leading UTF-8 BOM (`\u{FEFF}`) so Windows JSON files
/// previously edited by Notepad or PowerShell 5.1 still parse cleanly.
pub fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// Whether **every** resolved target routes Claude Desktop through this Rayu
/// bridge on `port`. Used by the profile sync loop and strict configuration
/// probes.
pub fn desktop_targets_use_bridge(targets: &DesktopTargets, port: u16) -> bool {
    if targets.normal_configs.is_empty() || targets.third_party.is_empty() {
        return false;
    }
    for path in &targets.normal_configs {
        if read_json_string(path, "deploymentMode").as_deref() != Some("3p") {
            return false;
        }
    }
    targets
        .third_party
        .iter()
        .all(|target| third_party_uses_bridge(target, port))
}

fn third_party_uses_bridge(target: &DesktopThirdParty, port: u16) -> bool {
    if read_json_string(&target.desktop_config, "deploymentMode").as_deref() != Some("3p") {
        return false;
    }
    if read_json_string(&target.meta, "appliedId").as_deref() != Some(DESKTOP_PROFILE_ID) {
        return false;
    }
    if read_json_string(&target.profile, "inferenceProvider").as_deref() != Some("gateway") {
        return false;
    }
    let Some(url) = read_json_string(&target.profile, "inferenceGatewayBaseUrl") else {
        return false;
    };
    loopback_port(&url) == Some(port)
}

fn read_json_string(path: &Path, key: &str) -> Option<String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(_) => return None,
    };
    let clean = strip_utf8_bom(&bytes);
    if clean.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let map: Map<String, Value> = match serde_json::from_slice::<Value>(clean) {
        Ok(Value::Object(map)) => map,
        _ => return None,
    };
    map.get(key).and_then(Value::as_str).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_json(path: &Path, value: Value) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(path, serde_json::to_vec_pretty(&value).expect("encode")).expect("write");
    }

    #[test]
    fn windows_msix_family_matcher_accepts_known_and_rejects_unrelated() {
        for valid in [
            "Claude_pzs8sxrjxfjjc",
            "claude_abc123",
            "ClaudeNest_xyz",
            "AnthropicClaude_1.0",
            "Anthropic.Claude_pzs8sxrjxfjjc",
        ] {
            assert!(
                is_windows_msix_claude_family(valid),
                "expected {valid} to match"
            );
        }
        for invalid in ["Claude_", "Microsoft.Edge_8wekyb3d8bbwe", "MyClaude_1", ""] {
            assert!(
                !is_windows_msix_claude_family(invalid),
                "expected {invalid} to be rejected"
            );
        }
    }

    #[test]
    fn windows_targets_always_include_msix_local_and_roaming_even_before_first_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let local = dir.path().join("AppData").join("Local");
        let pkg = local.join("Packages").join("Claude_pzs8sxrjxfjjc");
        // Brand-new MSIX package before first launch: neither LocalCache\Local
        // nor LocalCache\Roaming exists yet — both must still be targeted.
        std::fs::create_dir_all(&pkg).expect("msix package dir");

        let targets = desktop_targets_for(DesktopOs::Windows, &home, Some(&local)).expect("win");
        assert_eq!(targets.normal_configs.len(), 3);
        assert_eq!(
            targets.normal_configs[0],
            local.join("Claude").join("claude_desktop_config.json")
        );
        assert_eq!(
            targets.normal_configs[1],
            pkg.join("LocalCache")
                .join("Local")
                .join("Claude")
                .join("claude_desktop_config.json")
        );
        assert_eq!(
            targets.normal_configs[2],
            pkg.join("LocalCache")
                .join("Roaming")
                .join("Claude")
                .join("claude_desktop_config.json")
        );
        assert_eq!(targets.third_party.len(), 3);
        assert_eq!(
            targets.third_party[2].desktop_config,
            pkg.join("LocalCache")
                .join("Roaming")
                .join("Claude-3p")
                .join("claude_desktop_config.json")
        );
    }

    #[test]
    fn windows_targets_include_classic_roaming_when_present() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let local = dir.path().join("AppData").join("Local");
        let roaming = dir.path().join("AppData").join("Roaming");
        std::fs::create_dir_all(roaming.join("Claude")).expect("roaming claude");

        let targets = desktop_targets_for(DesktopOs::Windows, &home, Some(&local)).expect("win");
        assert_eq!(targets.normal_configs.len(), 2);
        assert_eq!(
            targets.normal_configs[1],
            roaming.join("Claude").join("claude_desktop_config.json")
        );
        assert_eq!(
            targets.third_party[1].desktop_config,
            roaming.join("Claude-3p").join("claude_desktop_config.json")
        );
    }

    #[test]
    fn desktop_targets_use_bridge_handles_utf8_bom_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let local = dir.path().join("LocalAppData");
        let targets = desktop_targets_for(DesktopOs::Mac, &home, Some(&local)).expect("mac");

        let bom_normal = [&[0xEF, 0xBB, 0xBF][..], br#"{"deploymentMode":"3p"}"#].concat();
        std::fs::create_dir_all(targets.normal_configs[0].parent().unwrap()).unwrap();
        std::fs::write(&targets.normal_configs[0], bom_normal).unwrap();

        write_json(
            &targets.third_party[0].desktop_config,
            json!({"deploymentMode": "3p"}),
        );
        write_json(
            &targets.third_party[0].meta,
            json!({"appliedId": DESKTOP_PROFILE_ID}),
        );
        write_json(
            &targets.third_party[0].profile,
            json!({
                "inferenceProvider": "gateway",
                "inferenceGatewayBaseUrl": "http://127.0.0.1:7645"
            }),
        );

        assert!(desktop_targets_use_bridge(&targets, 7645));
        assert!(!desktop_targets_use_bridge(&targets, 7646));
    }
}
