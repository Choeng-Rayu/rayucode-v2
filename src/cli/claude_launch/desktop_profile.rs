//! Claude Desktop third-party inference profile management.
//!
//! Claude Desktop keeps its settings in a handful of JSON files: a normal
//! `claude_desktop_config.json` used for first-party inference, a parallel
//! `-3p` profile tree used for third-party gateways, and inside that tree a
//! `configLibrary` holding per-deployment profiles plus `_meta.json` naming the
//! applied one. Pointing the app at Rayu means writing a managed deployment
//! profile and flipping every tree to third-party mode; restoring means undoing
//! exactly those writes while leaving unrelated user settings alone.
//!
//! This module is deliberately pure: it only touches the filesystem and takes
//! the OS plus path roots as parameters so both layouts are testable anywhere.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Managed deployment profile id. The shape must stay UUID-like because Claude
/// Desktop keys its profile library by it. Fixed (not random) so repeated runs
/// update the same profile instead of accumulating entries.
pub(crate) const PROFILE_ID: &str = "00000000-0000-4000-8000-0000000072a4";

/// Display name Claude Desktop shows for the managed deployment.
pub(crate) const PROFILE_NAME: &str = "Rayu";

/// Loopback port the Rayu Desktop bridge listens on by default.
pub(crate) const DEFAULT_DESKTOP_PORT: u16 = 7645;

/// Cowork needs unrestricted egress for user-configured plugins and MCP
/// servers. Restore removes this override with the rest of our keys.
const EGRESS_HOSTS: [&str; 1] = ["*"];

/// Profile keys Rayu injects. Restore deletes them, matching upstream Claude
/// Desktop's own restore behavior for third-party profiles. The gateway API key
/// and `chatTabEnabled` are intentionally kept: they belong to whichever
/// deployment the user runs afterwards.
const INJECTED_PROFILE_KEYS: [&str; 9] = [
    "inferenceProvider",
    "inferenceGatewayBaseUrl",
    "inferenceGatewayAuthScheme",
    "deploymentDisplayName",
    "inferenceModels",
    "coworkEgressAllowedHosts",
    "autoModeEnabled",
    "disableEssentialTelemetry",
    "disableNonessentialTelemetry",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Os {
    Mac,
    Windows,
    Linux,
}

impl Os {
    pub(crate) fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ThirdParty {
    pub desktop_config: PathBuf,
    pub meta: PathBuf,
    pub profile: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct Targets {
    pub normal_configs: Vec<PathBuf>,
    pub third_party: Vec<ThirdParty>,
}

/// One `inferenceModels` entry built from the bridge's `/v1/models` catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatalogRow {
    pub id: String,
    pub label: String,
    pub family_tier: String,
    pub is_family_default: bool,
    /// Claude model id Desktop treats this id as (`behavesAs`).
    pub behaves_as: Option<String>,
}

/// Resolve every file the profile touches for `os` rooted at `home` (and
/// `localappdata` on Windows, where the app may live under either the `Claude`
/// or the `Claude Nest` directory).
pub(crate) fn targets_for(os: Os, home: &Path, localappdata: Option<&Path>) -> Result<Targets> {
    match os {
        Os::Mac => {
            let base = home.join("Library").join("Application Support");
            Ok(targets_from_roots(
                vec![base.join("Claude")],
                vec![base.join("Claude-3p")],
            ))
        }
        Os::Windows => {
            let local = localappdata.ok_or_else(|| {
                anyhow!(
                    "Claude Desktop profile directory could not be resolved: %LOCALAPPDATA% is not set"
                )
            })?;
            let normal = pick_existing(&[local.join("Claude"), local.join("Claude Nest")]);
            let third_party =
                pick_existing(&[local.join("Claude-3p"), local.join("Claude Nest-3p")]);
            Ok(targets_from_roots(vec![normal], vec![third_party]))
        }
        Os::Linux => bail!("Claude Desktop is only available on macOS and Windows"),
    }
}

fn pick_existing(candidates: &[PathBuf]) -> PathBuf {
    candidates
        .iter()
        .find(|candidate| candidate.exists())
        .unwrap_or(&candidates[0])
        .clone()
}

fn targets_from_roots(normal_roots: Vec<PathBuf>, third_party_roots: Vec<PathBuf>) -> Targets {
    Targets {
        normal_configs: normal_roots
            .into_iter()
            .map(|root| root.join("claude_desktop_config.json"))
            .collect(),
        third_party: third_party_roots
            .into_iter()
            .map(|root| ThirdParty {
                desktop_config: root.join("claude_desktop_config.json"),
                meta: root.join("configLibrary").join("_meta.json"),
                profile: root
                    .join("configLibrary")
                    .join(format!("{PROFILE_ID}.json")),
            })
            .collect(),
    }
}

/// Point Claude Desktop at the Rayu bridge, pinning the routes it advertises so
/// the picker shows Rayu model names instead of names Claude derives from the
/// route id.
///
/// Third-party assets are written before the normal config: a failure part-way
/// leaves Claude still in first-party mode rather than half-switched.
pub(crate) fn configure(
    targets: &Targets,
    base_url: &str,
    api_key: &str,
    auto_mode: bool,
    models: &[CatalogRow],
) -> Result<()> {
    for target in &targets.third_party {
        write_profile(&target.profile, base_url, api_key, auto_mode, models)?;
        write_meta(&target.meta)?;
        write_object(&target.desktop_config, &mut |map| {
            put(map, "deploymentMode", json!("3p"));
            Ok(())
        })?;
    }
    for path in &targets.normal_configs {
        write_object(path, &mut |map| {
            put(map, "deploymentMode", json!("3p"));
            Ok(())
        })?;
    }
    Ok(())
}

/// Undo [`configure`]. Files that are missing or blank are left untouched so a
/// fresh install does not sprout stray profiles.
pub(crate) fn restore(targets: &Targets) -> Result<()> {
    for path in &targets.normal_configs {
        patch_existing(path, &mut |map| {
            put(map, "deploymentMode", json!("1p"));
            Ok(())
        })?;
    }
    for target in &targets.third_party {
        patch_existing(&target.desktop_config, &mut |map| {
            put(map, "deploymentMode", json!("1p"));
            Ok(())
        })?;
        restore_meta(&target.meta)?;
        patch_existing(&target.profile, &mut |map| {
            put(map, "disableDeploymentModeChooser", json!(false));
            for key in INJECTED_PROFILE_KEYS {
                map.remove(key);
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Whether Claude Desktop is routed through the Rayu bridge on the default port.
///
/// Profile-state probe: the launch flow itself only writes, but the contract it
/// keeps is defined in terms of these predicates, so they live beside the writes
/// they describe and are covered by the module tests.
#[allow(dead_code)]
pub(crate) fn uses_bridge(targets: &Targets) -> bool {
    uses_bridge_at(targets, DEFAULT_DESKTOP_PORT)
}

/// [`uses_bridge`] for an explicit bridge port.
pub(crate) fn uses_bridge_at(targets: &Targets, port: u16) -> bool {
    targets_use_bridge(targets, port)
}

/// Whether the managed profile is fully applied *and* still carries every
/// auxiliary setting Rayu depends on.
#[allow(dead_code)]
pub(crate) fn is_configured(targets: &Targets, base_url: &str, auto_mode: bool) -> bool {
    let Some(port) = loopback_port(base_url) else {
        return false;
    };
    if !targets_use_bridge(targets, port) {
        return false;
    }
    targets
        .third_party
        .iter()
        .all(|target| third_party_configured(target, auto_mode))
}

fn targets_use_bridge(targets: &Targets, port: u16) -> bool {
    if targets.normal_configs.is_empty() || targets.third_party.is_empty() {
        return false;
    }
    for path in &targets.normal_configs {
        if read_string(path, "deploymentMode").as_deref() != Some("3p") {
            return false;
        }
    }
    for target in &targets.third_party {
        if read_string(&target.desktop_config, "deploymentMode").as_deref() != Some("3p") {
            return false;
        }
        if read_string(&target.meta, "appliedId").as_deref() != Some(PROFILE_ID) {
            return false;
        }
        if read_string(&target.profile, "inferenceProvider").as_deref() != Some("gateway") {
            return false;
        }
        let Some(url) = read_string(&target.profile, "inferenceGatewayBaseUrl") else {
            return false;
        };
        if loopback_port(&url) != Some(port) {
            return false;
        }
    }
    true
}

fn third_party_configured(target: &ThirdParty, auto_mode: bool) -> bool {
    let Some(profile) = read_object(&target.profile).ok().flatten() else {
        return false;
    };
    if profile
        .get("inferenceGatewayApiKey")
        .and_then(Value::as_str)
        .is_none_or(|key| key.trim().is_empty())
    {
        return false;
    }
    if profile.get("deploymentDisplayName").and_then(Value::as_str) != Some(PROFILE_NAME) {
        return false;
    }
    match profile.get("coworkEgressAllowedHosts") {
        Some(Value::Array(hosts)) => {
            let matches = hosts.len() == EGRESS_HOSTS.len()
                && hosts
                    .iter()
                    .zip(EGRESS_HOSTS)
                    .all(|(host, want)| host.as_str() == Some(want));
            if !matches {
                return false;
            }
        }
        _ => return false,
    }
    if profile
        .get("disableEssentialTelemetry")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return false;
    }
    if profile
        .get("disableNonessentialTelemetry")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return false;
    }
    profile.get("autoModeEnabled").and_then(Value::as_bool) == Some(auto_mode)
}

/// Parse `http://127.0.0.1:<port>` and return the port. Anything with a userinfo
/// section, path, query, fragment, other scheme, or another host is not our
/// bridge.
fn loopback_port(url: &str) -> Option<u16> {
    let rest = url.trim().strip_prefix("http://")?;
    if rest.contains(['@', '?', '#', '/']) {
        return None;
    }
    let (host, port) = rest.rsplit_once(':')?;
    if !host.eq_ignore_ascii_case("127.0.0.1") {
        return None;
    }
    port.parse().ok()
}

fn write_profile(
    path: &Path,
    base_url: &str,
    api_key: &str,
    auto_mode: bool,
    models: &[CatalogRow],
) -> Result<()> {
    let entries = inference_entries(models);

    write_object(path, &mut |map| {
        put(map, "inferenceProvider", json!("gateway"));
        put(map, "inferenceGatewayBaseUrl", json!(base_url));
        put(map, "inferenceGatewayApiKey", json!(api_key));
        put(map, "inferenceGatewayAuthScheme", json!("bearer"));
        put(map, "deploymentDisplayName", json!(PROFILE_NAME));
        put(map, "chatTabEnabled", json!(true));
        if entries.is_empty() {
            map.remove("inferenceModels");
        } else {
            put(map, "inferenceModels", Value::Array(entries.clone()));
        }
        put(map, "disableDeploymentModeChooser", json!(true));
        put(map, "coworkEgressAllowedHosts", json!(EGRESS_HOSTS));
        put(map, "disableEssentialTelemetry", json!(true));
        put(map, "disableNonessentialTelemetry", json!(true));
        put(map, "autoModeEnabled", json!(auto_mode));
        Ok(())
    })
}

/// Profile `inferenceModels` entries for `models`, skipping blank ids.
fn inference_entries(models: &[CatalogRow]) -> Vec<Value> {
    models
        .iter()
        .filter_map(|row| {
            let id = row.id.trim();
            if id.is_empty() {
                return None;
            }
            let mut entry = Map::new();
            entry.insert("name".to_string(), json!(id));
            let label = row.label.trim();
            if !label.is_empty() && label != id {
                entry.insert("labelOverride".to_string(), json!(label));
            }
            let tier = row.family_tier.trim();
            if !tier.is_empty() {
                entry.insert("anthropicFamilyTier".to_string(), json!(tier));
            }
            if row.is_family_default {
                entry.insert("isFamilyDefault".to_string(), json!(true));
            }
            if let Some(behaves_as) = row
                .behaves_as
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                entry.insert("behavesAs".to_string(), json!(behaves_as));
            }
            Some(Value::Object(entry))
        })
        .collect()
}

/// Replace only the model list of a profile that still routes Claude Desktop
/// through the Rayu bridge on `port`, so models the gateway adds later reach
/// the picker without another `rayu --claude-app`. A restored or foreign
/// profile, or an empty catalog (a failed read), is left untouched.
pub(crate) fn sync_models(targets: &Targets, port: u16, models: &[CatalogRow]) -> Result<()> {
    let entries = inference_entries(models);
    if entries.is_empty() || !targets_use_bridge(targets, port) {
        return Ok(());
    }
    for target in &targets.third_party {
        patch_existing(&target.profile, &mut |map| {
            put(map, "inferenceModels", Value::Array(entries.clone()));
            Ok(())
        })?;
    }
    Ok(())
}

fn write_meta(path: &Path) -> Result<()> {
    write_object(path, &mut |map| {
        put(map, "appliedId", json!(PROFILE_ID));
        let mut entries: Vec<Value> = match map.get("entries") {
            Some(Value::Array(entries)) => entries.clone(),
            _ => Vec::new(),
        };
        entries.retain(|entry| entry.get("id").and_then(Value::as_str) != Some(PROFILE_ID));
        entries.push(json!({ "id": PROFILE_ID, "name": PROFILE_NAME }));
        put(map, "entries", Value::Array(entries));
        Ok(())
    })
}

fn restore_meta(path: &Path) -> Result<()> {
    let Some(mut map) = read_object(path)? else {
        return Ok(());
    };
    if map.is_empty() {
        return Ok(());
    }

    let mut changed = false;
    if map.get("appliedId").and_then(Value::as_str) == Some(PROFILE_ID) {
        map.remove("appliedId");
        changed = true;
    }
    if let Some(Value::Array(entries)) = map.get("entries").cloned() {
        let filtered: Vec<Value> = entries
            .into_iter()
            .filter(|entry| {
                let ours = entry.get("id").and_then(Value::as_str) == Some(PROFILE_ID);
                changed |= ours;
                !ours
            })
            .collect();
        put(&mut map, "entries", Value::Array(filtered));
    }
    if !changed {
        return Ok(());
    }
    write_map(path, &map, false)
}

/// Read-modify-write, creating the file (and its parents) when absent.
/// Unparseable JSON is an error so a malformed user config is never clobbered.
fn write_object(
    path: &Path,
    apply: &mut dyn FnMut(&mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    let mut map = read_object(path)?.unwrap_or_default();
    apply(&mut map)?;
    write_map(path, &map, is_profile_file(path))
}

/// Read-modify-write that does nothing when the file is absent or blank, so
/// restore never conjures settings the user did not have.
fn patch_existing(
    path: &Path,
    apply: &mut dyn FnMut(&mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    let Some(mut map) = read_object(path)? else {
        return Ok(());
    };
    apply(&mut map)?;
    write_map(path, &map, is_profile_file(path))
}

/// Small wrapper so the profile writes read as key/value pairs rather than
/// `Map::insert` plumbing.
fn put(map: &mut Map<String, Value>, key: &str, value: Value) {
    map.insert(key.to_string(), value);
}

fn is_profile_file(path: &Path) -> bool {
    path.file_stem().and_then(|stem| stem.to_str()) == Some(PROFILE_ID)
}

fn read_string(path: &Path, key: &str) -> Option<String> {
    read_object(path)
        .ok()
        .flatten()?
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `None` means the file is missing or blank; the caller decides whether that
/// is a no-op.
fn read_object(path: &Path) -> Result<Option<Map<String, Value>>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read Claude Desktop settings {}", path.display()));
        }
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Claude Desktop settings {}", path.display()))?;
    match value {
        Value::Object(map) => Ok(Some(map)),
        _ => bail!(
            "parse Claude Desktop settings {}: expected a JSON object",
            path.display()
        ),
    }
}

fn write_map(path: &Path, map: &Map<String, Value>, secret: bool) -> Result<()> {
    let mut text = serde_json::to_string_pretty(map)
        .with_context(|| format!("serialize Claude Desktop settings {}", path.display()))?;
    text.push('\n');
    let data = text.as_bytes();

    // Claude Desktop rewrites these files itself; skip the write (and the
    // backup) when the content already matches so repeated runs are inert.
    if std::fs::read(path).is_ok_and(|existing| existing == data) {
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    backup_once(path, secret)?;
    write_atomic(path, data, secret)
}

/// Keep one copy of the file as it was before Rayu first touched it, so the user
/// can always recover their pre-Rayu state.
fn backup_once(path: &Path, secret: bool) -> Result<()> {
    let Some(name) = path.file_name() else {
        return Ok(());
    };
    let backup = path.with_file_name(format!("{}.rayu-backup", name.to_string_lossy()));
    if backup.exists() {
        return Ok(());
    }
    match std::fs::read(path) {
        Ok(bytes) => write_atomic(&backup, &bytes, secret)
            .with_context(|| format!("back up {}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("read {} before backup", path.display())),
    }
}

/// Temp file in the destination directory, then rename. Atomic on both Unix and
/// Windows for same-directory renames, and never leaves a partially written file
/// at `path`.
fn write_atomic(path: &Path, data: &[u8], owner_only: bool) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: AtomicU64 = AtomicU64::new(0);
    #[cfg(not(unix))]
    let _ = owner_only;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("invalid Claude Desktop settings path {}", path.display()))?;

    let mut last_error = None;
    let mut opened = None;
    for _ in 0..8 {
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.subsec_nanos())
            .unwrap_or_default();
        let candidate = parent.join(format!(
            ".{}.{}.{}.{}.tmp",
            name.to_string_lossy(),
            std::process::id(),
            nanos,
            nonce
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if owner_only {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                opened = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                last_error = Some(error);
                continue;
            }
            Err(error) => return Err(error).context("create temporary settings file"),
        }
    }

    let Some((tmp_path, mut file)) = opened else {
        return Err(last_error
            .map(anyhow::Error::from)
            .unwrap_or_else(|| anyhow!("could not create a temporary settings file"))
            .context(format!("write {}", path.display())));
    };

    let write_result = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    let result = write_result
        .map_err(anyhow::Error::from)
        .and_then(|()| std::fs::rename(&tmp_path, path).map_err(anyhow::Error::from));

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result.map_err(|error| error.context(format!("write {}", path.display())))
}

#[cfg(test)]
#[path = "desktop_profile_tests.rs"]
mod tests;
