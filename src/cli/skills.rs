//! Standalone CLI commands for inspecting, installing, and toggling Agent Skills.

use anyhow::Result;
use serde_json::json;

use super::args::SkillsCommand;
use crate::skill::install::{SkillInstallScope, install_skills};
use crate::skill::{SkillRegistry, endorsed_skills};

pub(crate) async fn run(action: SkillsCommand) -> Result<()> {
    match action {
        SkillsCommand::List { json: as_json } => {
            let cwd = std::env::current_dir().ok();
            let (registry, disabled) = SkillRegistry::load_all_for_working_dir(cwd.as_deref())?;
            let mut loaded = registry.list();
            loaded.sort_by(|a, b| a.name.cmp(&b.name));

            if as_json {
                let loaded_rows: Vec<_> = loaded
                    .iter()
                    .map(|skill| {
                        let is_disabled = disabled
                            .iter()
                            .any(|d| d.trim().eq_ignore_ascii_case(&skill.name));
                        json!({
                            "name": skill.name,
                            "description": skill.description,
                            "path": skill.path,
                            "enabled": !is_disabled,
                        })
                    })
                    .collect();
                let endorsed_rows: Vec<_> = endorsed_skills()
                    .iter()
                    .map(|skill| {
                        json!({
                            "name": skill.name,
                            "description": skill.description,
                            "category": skill.category,
                            "source": skill.source,
                            "install": skill.install,
                            "installed": registry.contains(skill.name),
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "skills": loaded_rows,
                        "disabled": disabled,
                        "endorsed": endorsed_rows,
                    }))?
                );
                return Ok(());
            }

            if loaded.is_empty() {
                println!(
                    "No skills loaded. Install Obsidian Connectors with `rayu skills install obsidian` or add SKILL.md files under ~/.rayu/skills/."
                );
            } else {
                println!("Loaded skills ({}):", loaded.len());
                for skill in &loaded {
                    let is_disabled = disabled
                        .iter()
                        .any(|d| d.trim().eq_ignore_ascii_case(&skill.name));
                    let status = if is_disabled { " [disabled]" } else { "" };
                    println!("  /{}{}", skill.name, status);
                    println!("    {}", skill.description);
                    println!("    {}", skill.path.display());
                }
            }

            println!("\nEndorsed skills:");
            let mut categories: Vec<&str> = Vec::new();
            for skill in endorsed_skills() {
                if !categories.contains(&skill.category) {
                    categories.push(skill.category);
                }
            }
            for category in categories {
                let items: Vec<_> = endorsed_skills()
                    .iter()
                    .filter(|s| s.category == category)
                    .collect();
                let installed_count = items.iter().filter(|s| registry.contains(s.name)).count();
                println!(
                    "  {} ({}/{} installed):",
                    category,
                    installed_count,
                    items.len()
                );
                for skill in items {
                    let marker = if registry.contains(skill.name) {
                        "installed"
                    } else {
                        "not installed"
                    };
                    println!("    - /{} [{}]", skill.name, marker);
                }
            }
        }
        SkillsCommand::Install {
            source,
            skills,
            project,
            json: as_json,
        } => {
            let scope = if project {
                SkillInstallScope::Project
            } else {
                SkillInstallScope::Global
            };
            let cwd = std::env::current_dir().ok();
            let outcome = install_skills(&source, &skills, scope, cwd.as_deref()).await?;

            if as_json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
                return Ok(());
            }

            println!(
                "Installed {} skill{} from {} into {} ({}):",
                outcome.installed.len(),
                if outcome.installed.len() == 1 {
                    ""
                } else {
                    "s"
                },
                outcome.source,
                outcome.target_dir.display(),
                outcome.scope,
            );
            for rec in &outcome.installed {
                let verb = if rec.updated { "updated" } else { "installed" };
                println!("  /{} [{}] -> {}", rec.name, verb, rec.path.display());
            }
            println!(
                "\nIf a RayuCode session is already open, run `/skills` or `skill_manage reload_all` to refresh its skill list."
            );
        }
        SkillsCommand::Enable { name } => {
            let clean = name.trim().trim_start_matches('/');
            crate::config::Config::set_skill_disabled(clean, false)?;
            println!("Enabled skill '/{clean}'.");
        }
        SkillsCommand::Disable { name } => {
            let clean = name.trim().trim_start_matches('/');
            crate::config::Config::set_skill_disabled(clean, true)?;
            println!("Disabled skill '/{clean}'.");
        }
    }
    Ok(())
}
