use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub(crate) enum SkillsCommand {
    /// List loaded skills and endorsed catalogs (including Obsidian Connectors)
    List {
        /// Print machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Install skills from a catalog alias (`obsidian`), docs URL (`https://obsidian.md/help/connectors`), endorsed skill name, or GitHub repo (`owner/repo`)
    Install {
        /// Source alias (`obsidian`), docs URL, endorsed skill name (`obsidian-markdown`), `owner/repo`, or GitHub URL
        source: String,
        /// Optional skill name filter(s) when installing from a multi-skill repository
        #[arg(long = "skill", value_name = "NAME")]
        skills: Vec<String>,
        /// Install into the current workspace (./.rayu/skills) instead of global (~/.rayu/skills)
        #[arg(long)]
        project: bool,
        /// Print machine-readable JSON output
        #[arg(long)]
        json: bool,
    },
    /// Enable a previously disabled skill in ~/.rayu/config.toml
    Enable {
        /// Skill name
        name: String,
    },
    /// Disable a skill in ~/.rayu/config.toml without deleting it
    Disable {
        /// Skill name
        name: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::{Args, Command};
    use clap::Parser;

    #[test]
    fn skills_cli_parses_supported_commands() {
        let args = Args::try_parse_from(["rayu", "skills", "list", "--json"]).unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Skills {
                action: SkillsCommand::List { json: true }
            })
        ));

        let args = Args::try_parse_from([
            "rayu",
            "skills",
            "install",
            "https://obsidian.md/help/connectors",
            "--skill",
            "obsidian-markdown",
            "--project",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Skills {
                action: SkillsCommand::Install {
                    source,
                    skills,
                    project: true,
                    json: true,
                }
            }) if source == "https://obsidian.md/help/connectors"
                && skills == vec!["obsidian-markdown".to_string()]
        ));

        let args = Args::try_parse_from(["rayu", "skills", "enable", "obsidian-cli"]).unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Skills {
                action: SkillsCommand::Enable { name }
            }) if name == "obsidian-cli"
        ));

        let args = Args::try_parse_from(["rayu", "skills", "disable", "obsidian-cli"]).unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Skills {
                action: SkillsCommand::Disable { name }
            }) if name == "obsidian-cli"
        ));
    }

    #[test]
    fn skills_cli_requires_action_and_target() {
        for argv in [
            vec!["rayu", "skills"],
            vec!["rayu", "skills", "install"],
            vec!["rayu", "skills", "enable"],
            vec!["rayu", "skills", "disable"],
        ] {
            assert!(Args::try_parse_from(argv).is_err());
        }
    }
}
