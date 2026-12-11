//! Native skill-pack installer for RayuCode.
//!
//! Resolves official skill packs (including Obsidian Connectors at
//! <https://obsidian.md/help/connectors>), endorsed skill names, and GitHub
//! repositories (`owner/repo` or `https://github.com/owner/repo`), downloads
//! the repository tarball safely, discovers valid `SKILL.md` directories, and
//! installs them into global (`~/.rayu/skills/`) or project-local
//! (`./.rayu/skills/`) storage.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use serde::Serialize;
use tar::{Archive, EntryType};
use url::Url;

use super::{SkillRegistry, endorsed_skills};

pub const OBSIDIAN_CONNECTORS_CATEGORY: &str = "Obsidian Connectors";
pub const OBSIDIAN_CONNECTORS_URL: &str = "https://obsidian.md/help/connectors";
pub const OBSIDIAN_SKILLS_OWNER: &str = "obsidianmd";
pub const OBSIDIAN_SKILLS_REPO: &str = "obsidian-skills";

const MAX_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 50 * 1024 * 1024;
const MAX_EXTRACTED_FILES: usize = 2_000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const DISCOVERY_MAX_DEPTH: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillInstallScope {
    #[default]
    Global,
    Project,
}

impl SkillInstallScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSkillSource {
    pub owner: String,
    pub repo: String,
    pub git_ref: Option<String>,
    /// Optional skill names to filter from the repository; empty installs all
    /// discovered skills.
    pub skill_filter: Vec<String>,
    /// Human-readable source label (e.g. `obsidianmd/obsidian-skills`).
    pub display_source: String,
}

impl ResolvedSkillSource {
    pub fn archive_url(&self) -> String {
        match self.git_ref.as_deref() {
            Some(reference) => format!(
                "https://github.com/{}/{}/archive/{}.tar.gz",
                self.owner, self.repo, reference
            ),
            None => format!(
                "https://github.com/{}/{}/archive/HEAD.tar.gz",
                self.owner, self.repo
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledSkillRecord {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub scope: &'static str,
    pub updated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillInstallOutcome {
    pub source: String,
    pub target_dir: PathBuf,
    pub scope: &'static str,
    pub installed: Vec<InstalledSkillRecord>,
}

/// Resolve the destination directory for skill installation.
pub fn resolve_install_dir(
    scope: SkillInstallScope,
    working_dir: Option<&Path>,
) -> Result<PathBuf> {
    match scope {
        SkillInstallScope::Global => Ok(crate::storage::rayu_dir()?.join("skills")),
        SkillInstallScope::Project => {
            let base = match working_dir {
                Some(dir) => dir.to_path_buf(),
                None => std::env::current_dir().context("resolve current working directory")?,
            };
            Ok(base.join(".rayu").join("skills"))
        }
    }
}

/// Resolve a user-supplied target (`obsidian`, `https://obsidian.md/help/connectors`,
/// an endorsed skill name like `obsidian-markdown`, `owner/repo`, or a GitHub URL)
/// into a concrete GitHub repository source and optional skill filter.
pub fn resolve_skill_source(
    target: &str,
    explicit_skills: &[String],
) -> Result<ResolvedSkillSource> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        bail!(
            "Skill source is required. Try `obsidian`, `https://obsidian.md/help/connectors`, an endorsed skill name, or `owner/repo`."
        );
    }

    let cleaned_explicit: Vec<String> = explicit_skills
        .iter()
        .map(|s| normalize_skill_arg(s))
        .filter(|s| !s.is_empty())
        .collect();

    let bare = trimmed.trim_start_matches('/');
    let lower = bare.to_ascii_lowercase();

    // 1. Named Obsidian Connectors pack aliases.
    if matches!(
        lower.as_str(),
        "obsidian" | "obsidian-connectors" | "obsidian-skills" | "obsidian@obsidian-skills"
    ) {
        return Ok(ResolvedSkillSource {
            owner: OBSIDIAN_SKILLS_OWNER.to_string(),
            repo: OBSIDIAN_SKILLS_REPO.to_string(),
            git_ref: None,
            skill_filter: cleaned_explicit,
            display_source: format!("{OBSIDIAN_SKILLS_OWNER}/{OBSIDIAN_SKILLS_REPO}"),
        });
    }

    // 2. URL inputs (Obsidian Connectors docs URL or GitHub repo URL).
    if trimmed.contains("://") {
        return resolve_url_source(trimmed, cleaned_explicit);
    }

    // 3. Endorsed skill name lookup (e.g., `obsidian-markdown`, `frontend-design`, `cuopt-install`).
    if let Some(endorsed) = endorsed_skills()
        .iter()
        .find(|skill| skill.name.eq_ignore_ascii_case(bare))
    {
        if let Some((owner, repo)) = endorsed_github_repo(endorsed) {
            let skill_filter = if cleaned_explicit.is_empty() {
                vec![endorsed.name.to_string()]
            } else {
                cleaned_explicit
            };
            return Ok(ResolvedSkillSource {
                owner: owner.to_string(),
                repo: repo.to_string(),
                git_ref: None,
                skill_filter,
                display_source: format!("{owner}/{repo}"),
            });
        }
        bail!(
            "Skill '{}' is bundled locally ({}) and does not have a remote GitHub installer.",
            endorsed.name,
            endorsed.source
        );
    }

    // 4. GitHub `owner/repo` shorthand.
    if let Some((owner, repo)) = parse_owner_repo_shorthand(trimmed) {
        return Ok(ResolvedSkillSource {
            owner: owner.to_string(),
            repo: repo.to_string(),
            git_ref: None,
            skill_filter: cleaned_explicit,
            display_source: format!("{owner}/{repo}"),
        });
    }

    bail!(
        "Unrecognized skill source '{trimmed}'. Pass `obsidian`, `https://obsidian.md/help/connectors`, an endorsed skill name, `owner/repo`, or a `https://github.com/<owner>/<repo>` URL."
    )
}

fn normalize_skill_arg(raw: &str) -> String {
    raw.trim().trim_start_matches('/').to_string()
}

fn endorsed_github_repo(skill: &super::EndorsedSkill) -> Option<(&'static str, &'static str)> {
    let source = skill.source.to_ascii_lowercase();
    if source.contains("obsidianmd/obsidian-skills") {
        return Some((OBSIDIAN_SKILLS_OWNER, OBSIDIAN_SKILLS_REPO));
    }
    if source.contains("anthropics/skills") {
        return Some(("anthropics", "skills"));
    }
    if source.contains("nvidia/skills") {
        return Some(("NVIDIA", "skills"));
    }
    None
}

fn resolve_url_source(raw_url: &str, explicit_skills: Vec<String>) -> Result<ResolvedSkillSource> {
    let url =
        Url::parse(raw_url).with_context(|| format!("Invalid skill source URL: {raw_url}"))?;
    if url.scheme() != "https" {
        bail!(
            "Skill source URL must use https:// (got '{}://').",
            url.scheme()
        );
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("Skill source URL must not contain embedded credentials.");
    }
    let host = url
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .unwrap_or_default();

    let path_segments: Vec<&str> = url
        .path_segments()
        .map(|segs| segs.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    // Official Obsidian Connectors documentation pages redirect to the official repo.
    if is_obsidian_connectors_url(&host, &path_segments) {
        return Ok(ResolvedSkillSource {
            owner: OBSIDIAN_SKILLS_OWNER.to_string(),
            repo: OBSIDIAN_SKILLS_REPO.to_string(),
            git_ref: None,
            skill_filter: explicit_skills,
            display_source: format!("{OBSIDIAN_SKILLS_OWNER}/{OBSIDIAN_SKILLS_REPO}"),
        });
    }

    if host == "github.com" || host == "www.github.com" {
        if path_segments.len() < 2 {
            bail!("GitHub URL must include owner and repository: {raw_url}");
        }
        let owner = path_segments[0];
        let repo = path_segments[1].trim_end_matches(".git");
        validate_github_segment(owner, "owner")?;
        validate_github_segment(repo, "repository")?;

        let git_ref = if path_segments.len() >= 4 && path_segments[2] == "tree" {
            let candidate = path_segments[3];
            validate_git_ref(candidate)?;
            Some(candidate.to_string())
        } else {
            None
        };

        return Ok(ResolvedSkillSource {
            owner: owner.to_string(),
            repo: repo.to_string(),
            git_ref,
            skill_filter: explicit_skills,
            display_source: format!("{owner}/{repo}"),
        });
    }

    bail!(
        "Unsupported skill source host '{host}'. Supported sources are https://obsidian.md/help/connectors and https://github.com/<owner>/<repo>."
    )
}

fn is_obsidian_connectors_url(host: &str, segments: &[&str]) -> bool {
    let lower_segs: Vec<String> = segments.iter().map(|s| s.to_ascii_lowercase()).collect();
    match host {
        "obsidian.md" | "www.obsidian.md" => {
            matches!(
                lower_segs
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                ["help", "connectors"] | ["help", "skills"] | ["connectors"]
            )
        }
        "help.obsidian.md" => {
            matches!(
                lower_segs
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice(),
                ["connectors"] | ["skills"] | ["extending-obsidian", "connectors"]
            )
        }
        _ => false,
    }
}

fn parse_owner_repo_shorthand(input: &str) -> Option<(&str, &str)> {
    let mut parts = input.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?.trim_end_matches(".git");
    if parts.next().is_some() {
        return None;
    }
    if validate_github_segment(owner, "owner").is_ok()
        && validate_github_segment(repo, "repository").is_ok()
    {
        Some((owner, repo))
    } else {
        None
    }
}

fn validate_github_segment(segment: &str, label: &str) -> Result<()> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains("..")
        || !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("Invalid GitHub {label} name '{segment}'.");
    }
    Ok(())
}

fn validate_git_ref(reference: &str) -> Result<()> {
    if reference.is_empty()
        || reference.contains("..")
        || reference.starts_with('/')
        || reference.ends_with('/')
        || !reference
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
    {
        bail!("Invalid git ref '{reference}'.");
    }
    Ok(())
}

/// Download and install skills from a resolved source into `scope`.
pub async fn install_skills(
    target: &str,
    explicit_skills: &[String],
    scope: SkillInstallScope,
    working_dir: Option<&Path>,
) -> Result<SkillInstallOutcome> {
    let resolved = resolve_skill_source(target, explicit_skills)?;
    let target_dir = resolve_install_dir(scope, working_dir)?;
    let archive_url = resolved.archive_url();
    let bytes = download_tar_gz(&archive_url).await?;
    let skill_filter = resolved.skill_filter.clone();
    let display_source = resolved.display_source.clone();

    tokio::task::spawn_blocking(move || {
        install_skills_from_tar_gz_bytes(&bytes, &target_dir, scope, &skill_filter, &display_source)
    })
    .await
    .context("skill installation worker task failed")?
}

async fn download_tar_gz(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .user_agent("rayucode-skill-installer")
        .build()
        .context("build HTTP client for skill installer")?;

    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("Failed to fetch skill archive from {url}"))?;

    if !response.status().is_success() {
        bail!(
            "Failed to download skill archive from {url} (HTTP {}).",
            response.status()
        );
    }

    if let Some(content_length) = response.content_length()
        && content_length as usize > MAX_ARCHIVE_BYTES
    {
        bail!(
            "Skill archive exceeds the {} MiB safety limit.",
            MAX_ARCHIVE_BYTES / (1024 * 1024)
        );
    }

    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    use futures::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.with_context(|| format!("Error reading skill archive from {url}"))?;
        if bytes.len().saturating_add(chunk.len()) > MAX_ARCHIVE_BYTES {
            bail!(
                "Skill archive exceeds the {} MiB safety limit.",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Extract a `.tar.gz` skill repository archive safely and install matched
/// skills into `target_dir`.
pub fn install_skills_from_tar_gz_bytes(
    archive_bytes: &[u8],
    target_dir: &Path,
    scope: SkillInstallScope,
    skill_filter: &[String],
    source_label: &str,
) -> Result<SkillInstallOutcome> {
    let staging_extract = tempfile::tempdir().context("create temp dir for skill archive")?;
    extract_tar_gz_safely(archive_bytes, staging_extract.path())?;

    let discovered = discover_skills_in_root(staging_extract.path());
    if discovered.is_empty() {
        bail!("No valid SKILL.md definitions found in '{source_label}'.");
    }

    let selected: Vec<&DiscoveredSkill> = if skill_filter.is_empty() {
        discovered.values().collect()
    } else {
        let mut wanted = Vec::new();
        let mut missing = Vec::new();
        for request in skill_filter {
            let needle = normalize_skill_arg(request);
            if let Some(found) = discovered.values().find(|entry| {
                entry.name.eq_ignore_ascii_case(&needle)
                    || entry.dir_name.eq_ignore_ascii_case(&needle)
            }) {
                if !wanted
                    .iter()
                    .any(|existing: &&DiscoveredSkill| existing.name == found.name)
                {
                    wanted.push(found);
                }
            } else {
                missing.push(needle);
            }
        }
        if !missing.is_empty() {
            let available: Vec<&str> = discovered.keys().map(String::as_str).collect();
            bail!(
                "Requested skill(s) not found in '{}': {}. Available skills: {}",
                source_label,
                missing.join(", "),
                available.join(", ")
            );
        }
        wanted
    };

    std::fs::create_dir_all(target_dir)
        .with_context(|| format!("create skills directory {}", target_dir.display()))?;

    let mut installed = Vec::with_capacity(selected.len());
    for skill in selected {
        let dest_dir = target_dir.join(&skill.install_dir_name);
        let updated = dest_dir.exists();
        install_single_skill_dir(&skill.source_dir, target_dir, &dest_dir)?;
        installed.push(InstalledSkillRecord {
            name: skill.name.clone(),
            description: skill.description.clone(),
            path: dest_dir.join("SKILL.md"),
            scope: scope.as_str(),
            updated,
        });
    }

    installed.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(SkillInstallOutcome {
        source: source_label.to_string(),
        target_dir: target_dir.to_path_buf(),
        scope: scope.as_str(),
        installed,
    })
}

fn extract_tar_gz_safely(archive_bytes: &[u8], dest_root: &Path) -> Result<()> {
    let decoder = GzDecoder::new(archive_bytes);
    let mut archive = Archive::new(decoder);
    let mut total_bytes: u64 = 0;
    let mut total_files: usize = 0;

    let entries = archive
        .entries()
        .context("read entries from gzipped tar archive")?;

    for entry in entries {
        let mut entry = entry.context("read tar entry")?;
        let entry_type = entry.header().entry_type();

        // Skip symlinks, hardlinks, FIFOs, and special device entries so an
        // untrusted archive cannot link outside the extraction sandbox.
        if !matches!(entry_type, EntryType::Regular | EntryType::Directory) {
            continue;
        }

        let raw_path = entry.path().context("decode tar entry path")?.into_owned();
        let safe_rel = sanitize_archive_path(&raw_path)?;
        if safe_rel.as_os_str().is_empty() {
            continue;
        }

        let target_path = dest_root.join(&safe_rel);
        if entry_type == EntryType::Directory {
            std::fs::create_dir_all(&target_path)
                .with_context(|| format!("create extracted directory {}", target_path.display()))?;
            continue;
        }

        total_files += 1;
        if total_files > MAX_EXTRACTED_FILES {
            bail!(
                "Skill archive contains more than {} files.",
                MAX_EXTRACTED_FILES
            );
        }

        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut file = std::fs::File::create(&target_path)
            .with_context(|| format!("create extracted file {}", target_path.display()))?;
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = entry.read(&mut buf).context("read tar entry data")?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(n as u64);
            if total_bytes > MAX_EXTRACTED_BYTES {
                bail!(
                    "Extracted skill archive exceeds the {} MiB safety limit.",
                    MAX_EXTRACTED_BYTES / (1024 * 1024)
                );
            }
            std::io::Write::write_all(&mut file, &buf[..n])?;
        }
    }

    Ok(())
}

fn sanitize_archive_path(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!(
                    "Unsafe path '{}' in skill archive (path traversal is not allowed).",
                    path.display()
                );
            }
        }
    }
    Ok(clean)
}

#[derive(Debug, Clone)]
struct DiscoveredSkill {
    name: String,
    description: String,
    dir_name: String,
    install_dir_name: String,
    source_dir: PathBuf,
}

fn discover_skills_in_root(root: &Path) -> BTreeMap<String, DiscoveredSkill> {
    let mut found: BTreeMap<String, DiscoveredSkill> = BTreeMap::new();
    let mut visited = HashSet::new();
    walk_for_skills(root, DISCOVERY_MAX_DEPTH, &mut visited, &mut found);
    found
}

fn walk_for_skills(
    dir: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    found: &mut BTreeMap<String, DiscoveredSkill>,
) {
    if depth == 0 || !visited.insert(dir.to_path_buf()) {
        return;
    }
    let skill_md = dir.join("SKILL.md");
    if skill_md.is_file()
        && let Ok(parsed) = SkillRegistry::parse_skill(&skill_md)
    {
        let dir_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&parsed.name)
            .to_string();
        if let Some(install_dir_name) = sanitize_skill_folder_name(&parsed.name)
            .or_else(|| sanitize_skill_folder_name(&dir_name))
        {
            found.entry(parsed.name.clone()).or_insert(DiscoveredSkill {
                name: parsed.name,
                description: parsed.description,
                dir_name,
                install_dir_name,
                source_dir: dir.to_path_buf(),
            });
            return;
        }
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !path.is_symlink())
        .collect();
    subdirs.sort();

    for subdir in subdirs {
        let Some(name) = subdir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if matches!(name, ".git" | "node_modules" | "target") {
            continue;
        }
        walk_for_skills(&subdir, depth - 1, visited, found);
    }
}

fn sanitize_skill_folder_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return None;
    }
    let slug: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() || !slug.chars().any(|c| c.is_ascii_alphanumeric()) {
        None
    } else {
        Some(slug)
    }
}

fn install_single_skill_dir(src_dir: &Path, target_parent: &Path, dest_dir: &Path) -> Result<()> {
    let staging = tempfile::Builder::new()
        .prefix(".rayu-skill-install-")
        .tempdir_in(target_parent)
        .with_context(|| {
            format!(
                "create staging directory inside {}",
                target_parent.display()
            )
        })?;
    let staged_skill = staging.path().join("skill");
    copy_dir_regular_files(src_dir, &staged_skill)?;

    if dest_dir.exists() {
        std::fs::remove_dir_all(dest_dir)
            .with_context(|| format!("replace existing skill directory {}", dest_dir.display()))?;
    }
    std::fs::rename(&staged_skill, dest_dir)
        .with_context(|| format!("move installed skill into {}", dest_dir.display()))?;
    Ok(())
}

fn copy_dir_regular_files(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        if src_path.is_symlink() {
            continue;
        }
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_regular_files(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
