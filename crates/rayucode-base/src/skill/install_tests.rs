use super::*;
use flate2::Compression;
use flate2::write::GzEncoder;

fn build_tar_gz(entries: &[(&str, &str)]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (path, content) in entries {
        let data = content.as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, *path, data)
            .expect("append tar entry");
    }
    let encoder = builder.into_inner().expect("finish tar");
    encoder.finish().expect("finish gzip")
}

#[test]
fn resolves_obsidian_aliases_and_docs_urls() {
    for input in [
        "obsidian",
        "Obsidian",
        "obsidian-connectors",
        "obsidian-skills",
        "obsidian@obsidian-skills",
        "https://obsidian.md/help/connectors",
        "https://obsidian.md/help/connectors/",
        "https://obsidian.md/help/skills",
        "https://help.obsidian.md/connectors",
        "https://github.com/obsidianmd/obsidian-skills",
        "https://github.com/obsidianmd/obsidian-skills.git",
        "obsidianmd/obsidian-skills",
    ] {
        let resolved = resolve_skill_source(input, &[]).unwrap_or_else(|e| {
            panic!("expected '{input}' to resolve, got error: {e}");
        });
        assert_eq!(resolved.owner, "obsidianmd", "input={input}");
        assert_eq!(resolved.repo, "obsidian-skills", "input={input}");
        assert!(resolved.skill_filter.is_empty(), "input={input}");
        assert_eq!(
            resolved.archive_url(),
            "https://github.com/obsidianmd/obsidian-skills/archive/HEAD.tar.gz"
        );
    }
}

#[test]
fn resolves_individual_endorsed_skills_to_filtered_repo() {
    let obs = resolve_skill_source("/obsidian-markdown", &[]).expect("resolve obsidian-markdown");
    assert_eq!(obs.owner, "obsidianmd");
    assert_eq!(obs.repo, "obsidian-skills");
    assert_eq!(obs.skill_filter, vec!["obsidian-markdown".to_string()]);

    let design = resolve_skill_source("frontend-design", &[]).expect("resolve frontend-design");
    assert_eq!(design.owner, "anthropics");
    assert_eq!(design.repo, "skills");
    assert_eq!(design.skill_filter, vec!["frontend-design".to_string()]);

    let cuda = resolve_skill_source("cuopt-install", &[]).expect("resolve cuopt-install");
    assert_eq!(cuda.owner, "NVIDIA");
    assert_eq!(cuda.repo, "skills");
    assert_eq!(cuda.skill_filter, vec!["cuopt-install".to_string()]);
}

#[test]
fn resolves_github_tree_ref_and_explicit_skill_filters() {
    let resolved = resolve_skill_source(
        "https://github.com/obsidianmd/obsidian-skills/tree/main",
        &["/obsidian-bases".to_string(), "defuddle".to_string()],
    )
    .expect("resolve tree ref");
    assert_eq!(resolved.git_ref.as_deref(), Some("main"));
    assert_eq!(
        resolved.archive_url(),
        "https://github.com/obsidianmd/obsidian-skills/archive/main.tar.gz"
    );
    assert_eq!(
        resolved.skill_filter,
        vec!["obsidian-bases".to_string(), "defuddle".to_string()]
    );
}

#[test]
fn rejects_unsafe_or_unsupported_sources() {
    for bad in [
        "",
        "http://github.com/obsidianmd/obsidian-skills",
        "https://user:secret@github.com/obsidianmd/obsidian-skills",
        "https://example.com/obsidian-skills",
        "../evil/repo",
        "optimization",
        "not-a-known-skill",
    ] {
        assert!(
            resolve_skill_source(bad, &[]).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
}

#[test]
fn installs_obsidian_plugin_skills_and_references_from_tarball() {
    let archive = build_tar_gz(&[
        (
            "obsidian-skills-main/plugins/obsidian/skills/obsidian-markdown/SKILL.md",
            "---\nname: obsidian-markdown\ndescription: Obsidian Flavored Markdown\n---\n\n# Markdown\n",
        ),
        (
            "obsidian-skills-main/plugins/obsidian/skills/obsidian-markdown/references/CALLOUTS.md",
            "# Callouts\n",
        ),
        (
            "obsidian-skills-main/plugins/obsidian/skills/obsidian-bases/SKILL.md",
            "---\nname: obsidian-bases\ndescription: Obsidian Bases\n---\n\n# Bases\n",
        ),
        (
            "obsidian-skills-main/plugins/obsidian/skills/defuddle/SKILL.md",
            "---\nname: defuddle\ndescription: Clean markdown extractor\n---\n\n# Defuddle\n",
        ),
    ]);

    let dest = tempfile::tempdir().expect("temp dest");
    let outcome = install_skills_from_tar_gz_bytes(
        &archive,
        dest.path(),
        SkillInstallScope::Global,
        &[],
        "obsidianmd/obsidian-skills",
    )
    .expect("install skills");

    assert_eq!(outcome.installed.len(), 3);
    assert!(outcome.installed.iter().all(|rec| !rec.updated));
    assert!(dest.path().join("obsidian-markdown/SKILL.md").is_file());
    assert!(
        dest.path()
            .join("obsidian-markdown/references/CALLOUTS.md")
            .is_file()
    );
    assert!(dest.path().join("obsidian-bases/SKILL.md").is_file());
    assert!(dest.path().join("defuddle/SKILL.md").is_file());

    // Re-installing marks existing skills as updated and preserves clean loadability.
    let second = install_skills_from_tar_gz_bytes(
        &archive,
        dest.path(),
        SkillInstallScope::Global,
        &["obsidian-markdown".to_string()],
        "obsidianmd/obsidian-skills",
    )
    .expect("update single skill");

    assert_eq!(second.installed.len(), 1);
    assert_eq!(second.installed[0].name, "obsidian-markdown");
    assert!(second.installed[0].updated);

    // Installed directory loads cleanly through SkillRegistry.
    let mut reg = SkillRegistry::default();
    reg.load_from_dir(dest.path())
        .expect("load installed skills");
    assert!(reg.contains("obsidian-markdown"));
    assert!(reg.contains("obsidian-bases"));
    assert!(reg.contains("defuddle"));
}

#[test]
fn rejects_missing_filtered_skill_with_available_list() {
    let archive = build_tar_gz(&[(
        "repo-main/skills/obsidian-markdown/SKILL.md",
        "---\nname: obsidian-markdown\ndescription: Markdown\n---\n\nBody\n",
    )]);
    let dest = tempfile::tempdir().expect("temp dest");
    let err = install_skills_from_tar_gz_bytes(
        &archive,
        dest.path(),
        SkillInstallScope::Project,
        &["nonexistent-skill".to_string()],
        "obsidianmd/obsidian-skills",
    )
    .expect_err("missing skill should fail");

    let msg = err.to_string();
    assert!(msg.contains("nonexistent-skill"), "err={msg}");
    assert!(msg.contains("obsidian-markdown"), "err={msg}");
}

#[test]
fn rejects_path_traversal_entries_in_archive() {
    // Build a raw tar with a `../escape.txt` entry (tar::Builder rejects `..` in
    // safe helpers, so write the path into header bytes directly).
    let mut header = tar::Header::new_gnu();
    let bad_path = b"../escape.txt";
    header.as_gnu_mut().unwrap().name[..bad_path.len()].copy_from_slice(bad_path);
    let data = b"owned";
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();

    let mut raw_tar = Vec::new();
    raw_tar.extend_from_slice(header.as_bytes());
    let mut padded = [0u8; 512];
    padded[..data.len()].copy_from_slice(data);
    raw_tar.extend_from_slice(&padded);
    raw_tar.extend_from_slice(&[0u8; 1024]);

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    std::io::Write::write_all(&mut encoder, &raw_tar).expect("write gz");
    let gz = encoder.finish().expect("finish gz");

    let dest = tempfile::tempdir().expect("temp dest");
    let err = install_skills_from_tar_gz_bytes(
        &gz,
        dest.path(),
        SkillInstallScope::Global,
        &[],
        "evil/repo",
    )
    .expect_err("path traversal must fail");
    assert!(
        err.to_string().contains("Unsafe path") || err.to_string().contains("traversal"),
        "unexpected error: {err}"
    );
}
