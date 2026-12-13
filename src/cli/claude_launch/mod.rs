//! `rayu --claude-code` / `rayu --claude-app` launch flows.
//!
//! The Rayu daemon serves a loopback, Anthropic-compatible endpoint ("the
//! bridge"). These launches start that daemon, verify the bridge answers, and
//! then hand a configured Claude Code or Claude Desktop the Rayu model catalog
//! as if it were Anthropic.

mod code;
mod common;
mod desktop;
mod model_picker;

use anyhow::{Result, bail};

use super::args::Args;

/// Which Claude client the command line asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchMode {
    /// `--claude-code`: exec Claude Code against the bridge.
    Code,
    /// `--claude-app`: point Claude Desktop at the bridge.
    Desktop,
    /// `--claude-app-restore`: undo the Claude Desktop profile.
    DesktopRestore,
}

/// Launch inputs shared by every mode.
///
/// `extra_args` are Claude Code's passthrough arguments (after `--`); the
/// Desktop modes ignore them.
pub(crate) struct LaunchOptions {
    pub(crate) model: Option<String>,
    pub(crate) yes: bool,
    pub(crate) extra_args: Vec<String>,
    pub(crate) interactive: bool,
}

pub(crate) use desktop::spawn_profile_sync as spawn_desktop_profile_sync;

/// Entry point for every Claude launch flag.
pub(crate) async fn run(args: Args) -> Result<()> {
    let Some(mode) = args.claude_launch_mode() else {
        bail!("internal error: no Claude launch mode selected");
    };
    validate_launch(mode, args.command.is_some(), &args.claude_args)?;

    let opts = LaunchOptions {
        model: args.model.clone(),
        yes: args.yes,
        extra_args: args.claude_args.clone(),
        interactive: common::is_interactive(),
    };

    match mode {
        LaunchMode::Code => code::run(&opts).await,
        LaunchMode::Desktop => desktop::run(&opts).await,
        LaunchMode::DesktopRestore => desktop::restore(&opts).await,
    }
}

/// Reject the combinations clap cannot express: a subcommand competes with the
/// launch for the rest of the command line, and passthrough arguments only have
/// a `claude` process to reach in Code mode.
fn validate_launch(mode: LaunchMode, has_subcommand: bool, extra_args: &[String]) -> Result<()> {
    if has_subcommand {
        bail!(
            "--claude-code, --claude-app and --claude-app-restore cannot be combined with a subcommand"
        );
    }
    if mode != LaunchMode::Code && !extra_args.is_empty() {
        bail!("arguments after `--` are only supported with --claude-code");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::LaunchMode;
    use crate::cli::args::Args;
    use clap::Parser;

    fn parse(argv: &[&str]) -> Args {
        let mut full = vec!["rayu"];
        full.extend_from_slice(argv);
        Args::try_parse_from(full).expect("arguments should parse")
    }

    #[test]
    fn parses_each_claude_flag() {
        assert_eq!(
            parse(&["--claude-code"]).claude_launch_mode(),
            Some(LaunchMode::Code)
        );
        assert_eq!(
            parse(&["--claude-app"]).claude_launch_mode(),
            Some(LaunchMode::Desktop)
        );
        assert_eq!(
            parse(&["--claude-app-restore"]).claude_launch_mode(),
            Some(LaunchMode::DesktopRestore)
        );
        // A normal flag selects no launch mode. (`--version` cannot be used:
        // clap short-circuits it into a DisplayVersion error, never an `Args`.)
        assert_eq!(parse(&["--model", "x"]).claude_launch_mode(), None);
    }

    #[test]
    fn claude_modes_are_mutually_exclusive() {
        for argv in [
            vec!["--claude-code", "--claude-app"],
            vec!["--claude-code", "--claude-app-restore"],
            vec!["--claude-app", "--claude-app-restore"],
        ] {
            let mut full = vec!["rayu"];
            full.extend_from_slice(&argv);
            assert!(Args::try_parse_from(full).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn passthrough_arguments_land_after_the_double_dash() {
        let args = parse(&["--claude-code", "--", "--verbose", "--model", "opus"]);
        assert_eq!(
            args.claude_args,
            vec![
                "--verbose".to_string(),
                "--model".to_string(),
                "opus".to_string()
            ]
        );

        // Passthrough flags never reach the Rayu parser.
        let args = parse(&["--claude-code", "--", "--socket", "/tmp/x"]);
        assert!(args.socket.is_none());
        assert_eq!(
            args.claude_args,
            vec!["--socket".to_string(), "/tmp/x".to_string()]
        );
    }

    #[test]
    fn claude_code_accepts_model_and_yes() {
        let args = parse(&["--claude-code", "-y", "--model", "rayu-sonnet-4-6"]);
        assert!(args.yes);
        assert_eq!(args.model.as_deref(), Some("rayu-sonnet-4-6"));
        assert!(args.claude_args.is_empty());
    }

    #[test]
    fn launch_modes_do_not_capture_subcommand_positionals() {
        // `run` owns its message positional; a trailing Claude flag must not
        // silently turn `rayu run "..."` into a launch.
        let args = parse(&["run", "hello"]);
        assert_eq!(args.claude_launch_mode(), None);
        assert!(args.command.is_some());
    }

    #[test]
    fn passthrough_without_claude_code_is_rejected() {
        let extra = vec!["extra".to_string()];
        let error = super::validate_launch(LaunchMode::Desktop, false, &extra)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--claude-code"), "{error}");

        let error = super::validate_launch(LaunchMode::DesktopRestore, false, &extra)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--claude-code"), "{error}");

        // Code mode is the one that has a `claude` process to hand them to.
        super::validate_launch(LaunchMode::Code, false, &extra).unwrap();
        super::validate_launch(LaunchMode::Desktop, false, &[]).unwrap();
    }

    #[test]
    fn launch_flags_are_rejected_alongside_a_subcommand() {
        let error = super::validate_launch(LaunchMode::Code, true, &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("subcommand"), "{error}");
    }
}
