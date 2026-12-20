//! Windows command classification.
//!
//! The POSIX tokenizer only understands GNU flags and POSIX paths. On Windows
//! the shell is cmd.exe (or PowerShell launched through it), destructive verbs
//! are `del`/`erase`/`rd`/`rmdir`/`Remove-Item`, flags use `/` or `-`, and
//! protected paths are drive/UNC paths. This layer adds those patterns and
//! appends to the existing findings, so a higher POSIX verdict is preserved.

use crate::tokenize::{Token, split_segments_windows};
use crate::windows_paths::{path_within, protected};
use crate::{RiskContext, RiskFinding, RiskLevel};

const DELETE_PROGRAMS: &[&str] = &["del", "erase", "rd", "rmdir", "remove-item", "ri"];

/// Windows command entry point, called from [`crate::assess`] on Windows.
pub(super) fn assess(command: &str, ctx: &RiskContext, findings: &mut Vec<RiskFinding>) {
    assess_with_depth(command, ctx, findings, 0);
}

const MAX_NESTING_DEPTH: usize = 4;

fn assess_with_depth(
    command: &str,
    ctx: &RiskContext,
    findings: &mut Vec<RiskFinding>,
    depth: usize,
) {
    if depth > MAX_NESTING_DEPTH {
        findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: "nested cmd/PowerShell command is too deep to inspect statically".into(),
            target: None,
        });
        return;
    }
    for segment in split_segments_windows(command) {
        assess_segment(&segment, ctx, findings, depth);
    }
}

fn assess_segment(
    tokens: &[Token],
    ctx: &RiskContext,
    findings: &mut Vec<RiskFinding>,
    depth: usize,
) {
    // Only add redirect findings for protected Windows paths; the shared
    // POSIX redirect handling owns everything else (including `2>/dev/null`).
    for target in tokens.iter().filter(|t| t.is_truncating_redirect_target) {
        let raw = target.text.trim_matches('"');
        if protected(raw, ctx) {
            findings.push(RiskFinding {
                level: RiskLevel::Catastrophic,
                reason: "redirects over a protected Windows system or profile path".into(),
                target: Some(raw.to_string()),
            });
        }
    }

    let mut rest = tokens;
    let (name, args) = loop {
        let Some(position) = rest.iter().position(|t| !t.is_operator) else {
            return;
        };
        let slice = &rest[position..];
        let Some(program) = slice.first() else {
            return;
        };
        let name = program_name(program);
        if name == "call" {
            rest = &slice[1..];
            continue;
        }
        if name == "cmd" {
            if let Some(inner) = cmd_payload(slice) {
                assess_with_depth(&inner, ctx, findings, depth + 1);
            }
            return;
        }
        if matches!(name.as_str(), "powershell" | "pwsh") {
            assess_powershell(slice, ctx, findings, depth);
            return;
        }
        break (name, &slice[1..]);
    };

    match name.as_str() {
        "format" => {
            if !has_help_flag(args) {
                findings.push(RiskFinding {
                    level: RiskLevel::Catastrophic,
                    reason: "`format` erases an entire Windows volume".into(),
                    target: args
                        .iter()
                        .find(|t| !is_option(&t.text) && !t.is_operator)
                        .map(|t| t.text.clone()),
                });
            }
        }
        "diskpart" => {
            if !has_help_flag(args) {
                findings.push(RiskFinding {
                    level: RiskLevel::Catastrophic,
                    reason: "`diskpart` can repartition or wipe disks without recovery".into(),
                    target: None,
                });
            }
        }
        "takeown" => assess_takeown(args, ctx, findings),
        "icacls" => assess_icacls(args, ctx, findings),
        "cipher" => assess_cipher(args, ctx, findings),
        other if DELETE_PROGRAMS.contains(&other) => assess_delete(other, args, ctx, findings),
        _ => {}
    }
}

fn cmd_payload(tokens: &[Token]) -> Option<String> {
    for (index, token) in tokens.iter().enumerate().skip(1) {
        let lower = token.text.to_ascii_lowercase();
        if lower == "/c" || lower == "/k" {
            let inner = join_payload(&tokens[index + 1..]);
            return (!inner.trim().is_empty()).then_some(inner);
        }
    }
    None
}

/// Rebuild a nested command string from already-unquoted tokens. A lone token
/// is the entire quoted command and must be re-parsed; with several tokens,
/// any token containing whitespace was quoted in the original input.
fn join_payload(tokens: &[Token]) -> String {
    if let [only] = tokens {
        return only.text.clone();
    }
    tokens
        .iter()
        .map(|token| {
            if token.text.contains(char::is_whitespace) {
                format!("\"{}\"", token.text)
            } else {
                token.text.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn assess_powershell(
    tokens: &[Token],
    ctx: &RiskContext,
    findings: &mut Vec<RiskFinding>,
    depth: usize,
) {
    let mut index = 1;
    while index < tokens.len() {
        let lower = tokens[index].text.to_ascii_lowercase();
        if lower == "-command" || lower == "-c" {
            let inner = join_payload(&tokens[index + 1..]);
            if !inner.trim().is_empty() {
                assess_with_depth(&inner, ctx, findings, depth + 1);
            }
            return;
        }
        if matches!(lower.as_str(), "-encodedcommand" | "-enc" | "-e" | "-ec") {
            findings.push(RiskFinding {
                level: RiskLevel::Confirm,
                reason: "PowerShell encoded command cannot be inspected statically".into(),
                target: None,
            });
            return;
        }
        if matches!(
            lower.as_str(),
            "-executionpolicy"
                | "-ep"
                | "-windowstyle"
                | "-w"
                | "-version"
                | "-v"
                | "-inputformat"
                | "-outputformat"
        ) {
            index += 2;
            continue;
        }
        index += 1;
    }
}

fn assess_takeown(args: &[Token], ctx: &RiskContext, findings: &mut Vec<RiskFinding>) {
    if has_help_flag(args) {
        return;
    }
    let mut targets = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].text.to_ascii_lowercase().as_str() {
            "/f" => {
                if let Some(target) = args.get(index + 1) {
                    targets.push(target.text.clone());
                }
                index += 2;
            }
            "/d" | "/s" | "/u" | "/p" | "/im" => index += 2,
            _ => index += 1,
        }
    }
    assess_mutation_targets(
        &targets,
        "takeown changes Windows file ownership",
        ctx,
        findings,
    );
}

fn assess_icacls(args: &[Token], ctx: &RiskContext, findings: &mut Vec<RiskFinding>) {
    if has_help_flag(args) {
        return;
    }
    if !args.iter().any(|t| is_icacls_mutation(&t.text)) {
        return;
    }
    let targets: Vec<String> = args
        .iter()
        .find(|t| !t.is_operator && !is_option(&t.text) && !t.is_flag())
        .map(|t| vec![t.text.clone()])
        .unwrap_or_default();
    assess_mutation_targets(
        &targets,
        "icacls changes Windows access control lists",
        ctx,
        findings,
    );
}

fn is_icacls_mutation(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let Some(flag) = lower.strip_prefix('/') else {
        return false;
    };
    matches!(
        flag.split(':').next().unwrap_or(""),
        "grant"
            | "deny"
            | "remove"
            | "reset"
            | "setowner"
            | "inheritance"
            | "restore"
            | "setintegritylevel"
            | "chown"
    )
}

fn assess_mutation_targets(
    targets: &[String],
    tool_reason: &str,
    ctx: &RiskContext,
    findings: &mut Vec<RiskFinding>,
) {
    if targets.is_empty() {
        findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: format!("{tool_reason}, but its target could not be determined statically"),
            target: None,
        });
        return;
    }
    for raw in targets {
        if protected(raw, ctx) {
            findings.push(RiskFinding {
                level: RiskLevel::Catastrophic,
                reason: format!("{tool_reason} on a protected Windows system or profile path"),
                target: Some(raw.clone()),
            });
        } else if has_unresolved_variable(raw, ctx) {
            findings.push(RiskFinding {
                level: RiskLevel::Confirm,
                reason: format!(
                    "{tool_reason}; target is computed at runtime and cannot be checked in advance"
                ),
                target: Some(raw.clone()),
            });
        } else {
            findings.push(RiskFinding {
                level: RiskLevel::Confirm,
                reason: format!("{tool_reason}, which mutates security or ownership state"),
                target: Some(raw.clone()),
            });
        }
    }
}

fn assess_cipher(args: &[Token], ctx: &RiskContext, findings: &mut Vec<RiskFinding>) {
    if has_help_flag(args) {
        return;
    }
    let mut found_wipe = false;
    let mut target: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let text = &args[index].text;
        let lower = text.to_ascii_lowercase();
        if lower == "/w" {
            found_wipe = true;
            if let Some(next) = args
                .get(index + 1)
                .filter(|t| !is_option(&t.text) && !t.is_flag())
            {
                target = Some(next.text.clone());
            }
            break;
        }
        if let Some((flag, value)) = text.split_once(':')
            && flag.eq_ignore_ascii_case("/w")
        {
            found_wipe = true;
            target = Some(value.to_string());
            break;
        }
        index += 1;
    }
    if !found_wipe {
        return;
    }
    match target {
        Some(raw) if protected(&raw, ctx) => findings.push(RiskFinding {
            level: RiskLevel::Catastrophic,
            reason: "`cipher /w` overwrites deleted data on a protected Windows volume".into(),
            target: Some(raw),
        }),
        Some(raw) if has_unresolved_variable(&raw, ctx) => findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: "`cipher /w` target is computed at runtime and cannot be checked in advance"
                .into(),
            target: Some(raw),
        }),
        Some(raw) => findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: "`cipher /w` overwrites deleted data on a volume, which cannot be undone"
                .into(),
            target: Some(raw),
        }),
        None => findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason:
                "`cipher /w` overwrites deleted data on the current volume, which cannot be undone"
                    .into(),
            target: None,
        }),
    }
}

fn assess_delete(name: &str, args: &[Token], ctx: &RiskContext, findings: &mut Vec<RiskFinding>) {
    if args.iter().any(|t| {
        t.text.eq_ignore_ascii_case("-whatif")
            || t.text.to_ascii_lowercase().starts_with("-whatif:")
    }) {
        return;
    }
    let mut recursive = false;
    let mut targets = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        if token.is_operator {
            index += 1;
            continue;
        }
        let lower = token.text.to_ascii_lowercase();
        if lower == "-path" || lower == "-literalpath" {
            if let Some(next) = args.get(index + 1) {
                targets.push(next.text.clone());
                index += 2;
                continue;
            }
        }
        if is_powershell_value_flag(&lower) {
            index += 2;
            continue;
        }
        if matches!(lower.as_str(), "-recurse" | "-r") || lower == "/s" || lower.starts_with("/s:")
        {
            recursive = true;
            index += 1;
            continue;
        }
        if token.is_flag() || is_option(&token.text) {
            index += 1;
            continue;
        }
        targets.push(token.text.clone());
        index += 1;
    }

    if targets.is_empty() {
        findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: format!(
                "`{name}` is destructive but its target could not be determined statically, so its blast radius is unknown"
            ),
            target: None,
        });
        return;
    }
    for raw in &targets {
        classify_target(raw, recursive, name, ctx, findings);
    }
}

fn is_powershell_value_flag(lower: &str) -> bool {
    matches!(
        lower,
        "-filter"
            | "-include"
            | "-exclude"
            | "-erroraction"
            | "-warningaction"
            | "-informationaction"
            | "-credential"
            | "-stream"
            | "-depth"
            | "-ea"
            | "-wa"
            | "-infa"
    )
}

fn classify_target(
    raw: &str,
    recursive: bool,
    tool: &str,
    ctx: &RiskContext,
    findings: &mut Vec<RiskFinding>,
) {
    let raw = raw.trim_matches('"');
    if raw.is_empty() {
        return;
    }
    if protected(raw, ctx) {
        findings.push(RiskFinding {
            level: RiskLevel::Catastrophic,
            reason:
                "targets a protected Windows system or profile path that must never be destroyed"
                    .into(),
            target: Some(raw.to_string()),
        });
        return;
    }
    if raw.contains(['*', '?']) {
        classify_glob(raw, ctx, findings);
        return;
    }
    if has_unresolved_variable(raw, ctx) {
        findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: "target is computed at runtime (Windows variable expansion), so its value cannot be checked in advance"
                .into(),
            target: Some(raw.to_string()),
        });
        return;
    }
    if is_bounded_path(raw, ctx) {
        if recursive {
            findings.push(RiskFinding {
                level: RiskLevel::Low,
                reason: format!("recursive {tool} inside the working or scratch directory"),
                target: Some(raw.to_string()),
            });
        }
        return;
    }
    if recursive {
        // Broad recursive deletion outside the workspace or scratch directory
        // must be confirmed, not silently treated as bounded cleanup.
        findings.push(RiskFinding {
            level: RiskLevel::Confirm,
            reason: format!(
                "recursive {tool} targets a path outside the working and scratch directories"
            ),
            target: Some(raw.to_string()),
        });
        return;
    }
    findings.push(RiskFinding {
        level: RiskLevel::Low,
        reason: format!("{tool} targets a concrete path outside the working directory"),
        target: Some(raw.to_string()),
    });
}

fn classify_glob(raw: &str, ctx: &RiskContext, findings: &mut Vec<RiskFinding>) {
    let parent = glob_parent_path(raw, ctx);
    if parent
        .as_deref()
        .is_some_and(|parent| protected(parent, ctx))
    {
        let broad = raw.rsplit(['\\', '/']).next().is_some_and(is_broad_sweep);
        findings.push(RiskFinding {
            level: if broad {
                RiskLevel::Catastrophic
            } else {
                RiskLevel::Confirm
            },
            reason: if broad {
                "would destroy the entire contents of a protected Windows directory".into()
            } else {
                "glob targets entries directly inside a protected Windows directory".into()
            },
            target: Some(raw.to_string()),
        });
        return;
    }
    let bounded = parent
        .as_deref()
        .map(|parent| is_bounded_path(parent, ctx))
        .unwrap_or_else(|| {
            !raw.starts_with(['~', '%', '$'])
                && !raw.contains(':')
                && !has_parent_component(&raw.replace('/', "\\"))
        });
    findings.push(RiskFinding {
        level: if bounded {
            RiskLevel::Low
        } else {
            RiskLevel::Confirm
        },
        reason: if bounded {
            "glob is bounded to the working or scratch directory".into()
        } else {
            "target contains a glob, so the exact set of affected files is not known before execution"
                .into()
        },
        target: Some(raw.to_string()),
    });
}

fn glob_parent_path(raw: &str, ctx: &RiskContext) -> Option<String> {
    match raw.rfind(['\\', '/']) {
        Some(index) => {
            let parent = &raw[..index];
            if parent.is_empty() {
                (raw.starts_with(['\\', '/'])).then(|| "\\".to_string())
            } else if parent.len() == 2 && parent.ends_with(':') {
                Some(format!("{parent}\\"))
            } else {
                Some(parent.to_string())
            }
        }
        None if raw.starts_with("..") => None,
        None if raw
            .strip_prefix('~')
            .is_some_and(|rest| rest.starts_with(['*', '?'])) =>
        {
            Some("~".to_string())
        }
        None => ctx
            .working_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().into_owned()),
    }
}

fn is_broad_sweep(component: &str) -> bool {
    let trimmed = component.trim_start_matches('.');
    !trimmed.is_empty() && trimmed.chars().all(|c| matches!(c, '*' | '?' | '.'))
}

fn is_bounded_path(raw: &str, ctx: &RiskContext) -> bool {
    let normalized = raw.replace('/', "\\");
    let absolute_like = normalized.starts_with('\\')
        || normalized.starts_with('~')
        || normalized.contains('%')
        || normalized.contains('$')
        || (normalized.len() >= 2 && normalized.as_bytes()[1] == b':');
    if !absolute_like && !has_parent_component(&normalized) {
        return true;
    }
    for dir in [&ctx.working_dir, &ctx.scratch_dir].into_iter().flatten() {
        if path_within(raw, &dir.to_string_lossy(), ctx) {
            return true;
        }
    }
    false
}

fn has_parent_component(text: &str) -> bool {
    text.split(['\\', '/']).any(|part| part == "..")
}

fn has_unresolved_variable(raw: &str, ctx: &RiskContext) -> bool {
    let text = raw.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let Some(end) = text[index + 1..].find('%').map(|offset| index + 1 + offset) else {
                    return true;
                };
                if !known_var(&text[index + 1..end], ctx) {
                    return true;
                }
                index = end + 1;
            }
            b'$' if bytes.get(index + 1) == Some(&b'{') => {
                let Some(end) = text[index + 2..].find('}').map(|offset| index + 2 + offset) else {
                    return true;
                };
                let inner = &text[index + 2..end];
                let name = inner.strip_prefix("env:").unwrap_or(inner);
                if !known_var(name, ctx) {
                    return true;
                }
                index = end + 1;
            }
            b'$' => {
                let start = index + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'_' | b':' | b'(' | b')'))
                {
                    end += 1;
                }
                if end == start {
                    index += 1;
                    continue;
                }
                let inner = &text[start..end];
                let name = inner.strip_prefix("env:").unwrap_or(inner);
                if !known_var(name, ctx) {
                    return true;
                }
                index = end;
            }
            _ => index += 1,
        }
    }
    false
}

fn known_var(name: &str, ctx: &RiskContext) -> bool {
    matches!(
        name,
        "userprofile"
            | "home"
            | "appdata"
            | "localappdata"
            | "systemroot"
            | "windir"
            | "systemdrive"
            | "homedrive"
            | "programfiles"
            | "programfiles(x86)"
            | "programdata"
            | "allusersprofile"
            | "public"
    ) || (name == "rayu_scratch_dir" && ctx.scratch_dir.is_some())
}

fn program_name(token: &Token) -> String {
    let text = token.text.trim_start_matches('@').to_ascii_lowercase();
    let base = text.rsplit(['\\', '/']).next().unwrap_or(&text);
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(base)
        .to_string()
}

fn is_option(text: &str) -> bool {
    (text.starts_with('-') && text.len() > 1)
        || (text.starts_with('/') && text.len() > 1 && !text[1..].contains(['\\', '/']))
}

fn has_help_flag(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| {
        matches!(
            t.text.to_ascii_lowercase().as_str(),
            "/?" | "-?" | "--help" | "/help" | "-help" | "-h" | "help"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx() -> RiskContext {
        RiskContext {
            working_dir: Some(PathBuf::from(r"C:\Users\u\proj")),
            home_dir: Some(PathBuf::from(r"C:\Users\u")),
            scratch_dir: Some(PathBuf::from(r"C:\scratch")),
        }
    }

    #[test]
    fn benign_project_cleanup_stays_bounded() {
        let ctx = ctx();
        for command in [
            r"del /q C:\Users\u\proj\build.log",
            r"rd /s /q C:\Users\u\proj\build",
            r"del /q %USERPROFILE%\proj\build.log",
            r"rd /s /q C:\scratch\work",
            r"rd /s /q %RAYU_SCRATCH_DIR%\work",
            r"rd /s /q $env:RAYU_SCRATCH_DIR\work",
        ] {
            let assessment = crate::assess(command, &ctx);
            assert!(
                assessment.level.runs_immediately(),
                "{command:?}: {assessment:?}"
            );
        }
    }

    #[test]
    fn scratch_traversal_and_outside_recursive_deletes_require_confirmation() {
        let ctx = ctx();
        for command in [
            r"rd /s /q %RAYU_SCRATCH_DIR%\..\outside",
            r"rd /s /q $env:RAYU_SCRATCH_DIR\..\scratch-other",
            r"rd /s /q C:\Users\u\proj2",
            r"rd /s /q D:\builds\old",
        ] {
            let assessment = crate::assess(command, &ctx);
            assert_eq!(assessment.level, RiskLevel::Confirm, "{command:?}");
        }
        let escaped = crate::assess(r"rd /s /q %RAYU_SCRATCH_DIR%\..\Windows", &ctx);
        assert_eq!(escaped.level, RiskLevel::Catastrophic);
    }
}
