//! Windows protected-path detection.
//!
//! Windows paths cannot be compared with the POSIX helpers: separators are
//! interchangeable, comparisons are case-insensitive, environment placeholders
//! are common, and a drive root or UNC share is a root in its own right.
//! Everything here is lexical and component-based so prefix lookalikes such as
//! `C:\WindowsOld` or `C:\Users\user2` are never mistaken for protected roots.

use crate::ProtectedPaths;

const WINDOWS_SYSTEM_RECURSIVE: &[&str] = &[
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
];

const WINDOWS_SYSTEM_EXACT: &[&str] = &[
    "Users",
    "$Recycle.Bin",
    "System Volume Information",
    "Recovery",
];

const WINDOWS_PROFILE_EXACT: &[&str] = &["AppData", "AppData/Roaming", "AppData/Local"];

const WINDOWS_PROFILE_RECURSIVE: &[&str] = &[
    "AppData/Roaming/Microsoft/Credentials",
    "AppData/Local/Microsoft/Credentials",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Root {
    Drive(char),
    Unc { server: String, share: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WinPath {
    root: Root,
    components: Vec<String>,
}

impl WinPath {
    fn is_under(&self, base: &WinPath) -> bool {
        !base.components.is_empty()
            && self.root == base.root
            && self.components.len() >= base.components.len()
            && self.components[..base.components.len()] == base.components[..]
    }
}

pub(super) fn protected(raw: &str, ctx: &crate::RiskContext) -> bool {
    let Some(path) = normalize_raw(raw, ctx) else {
        return false;
    };
    match &path.root {
        Root::Drive(_) => protected_drive_path(&path, ctx),
        Root::Unc { share, .. } => {
            // The UNC share root itself is never safe to wipe. A subpath is
            // only protected when an administrative drive share maps it onto
            // a protected local path (`\\localhost\C$\Windows`).
            if path.components.is_empty() {
                return true;
            }
            if let Some(drive) = admin_drive_share(share) {
                let mapped = WinPath {
                    root: Root::Drive(drive),
                    components: path.components.clone(),
                };
                return protected_drive_path(&mapped, ctx);
            }
            false
        }
    }
}

pub(super) fn path_within(raw: &str, base: &str, ctx: &crate::RiskContext) -> bool {
    let Some(path) = normalize_raw(raw, ctx) else {
        return false;
    };
    let Some(base) = normalize_raw(base, ctx) else {
        return false;
    };
    path.is_under(&base)
}

fn protected_drive_path(path: &WinPath, ctx: &crate::RiskContext) -> bool {
    let comps = &path.components;
    if comps.is_empty() {
        return true;
    }

    if WINDOWS_SYSTEM_RECURSIVE
        .iter()
        .any(|spec| matches_recursive(comps, spec))
    {
        return true;
    }
    if WINDOWS_SYSTEM_EXACT
        .iter()
        .any(|spec| matches_exact(comps, spec))
    {
        return true;
    }

    // Any `X:\Users\<name>` profile is protected, even when the caller did
    // not supply a home directory.
    if let Some(relative) = generic_profile_relative(comps) {
        if relative.is_empty() || protected_profile_subpath(relative) {
            return true;
        }
    }

    if let Some(home) = windows_home_path(ctx)
        && path.root == home.root
        && comps.len() >= home.components.len()
        && comps
            .iter()
            .zip(&home.components)
            .all(|(path_part, home_part)| path_part == home_part)
    {
        let relative = &comps[home.components.len()..];
        if relative.is_empty() || protected_profile_subpath(relative) {
            return true;
        }
    }

    false
}

fn protected_profile_subpath(relative: &[String]) -> bool {
    if ProtectedPaths::credential_subpaths()
        .iter()
        .chain(WINDOWS_PROFILE_RECURSIVE.iter())
        .any(|spec| matches_recursive(relative, spec))
    {
        return true;
    }
    ProtectedPaths::home_subpaths()
        .iter()
        .chain(WINDOWS_PROFILE_EXACT.iter())
        .any(|spec| matches_exact(relative, spec))
}

fn generic_profile_relative(components: &[String]) -> Option<&[String]> {
    if components.first()?.eq_ignore_ascii_case("users") && components.len() >= 2 {
        Some(&components[2..])
    } else {
        None
    }
}

fn admin_drive_share(share: &str) -> Option<char> {
    let bytes = share.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b'$' {
        Some((bytes[0] as char).to_ascii_lowercase())
    } else {
        None
    }
}

fn matches_recursive(components: &[String], spec: &str) -> bool {
    let mut count = 0;
    for part in spec.split(['/', '\\']).filter(|part| !part.is_empty()) {
        let Some(component) = components.get(count) else {
            return false;
        };
        if !component.eq_ignore_ascii_case(part) {
            return false;
        }
        count += 1;
    }
    count > 0
}

fn matches_exact(components: &[String], spec: &str) -> bool {
    let mut count = 0;
    for part in spec.split(['/', '\\']).filter(|part| !part.is_empty()) {
        let Some(component) = components.get(count) else {
            return false;
        };
        if !component.eq_ignore_ascii_case(part) {
            return false;
        }
        count += 1;
    }
    count > 0 && count == components.len()
}

fn normalize_raw(raw: &str, ctx: &crate::RiskContext) -> Option<WinPath> {
    let expanded = expand_prefixes(raw, ctx);
    let text = strip_namespace(&expanded);
    let default_drive = default_drive(ctx);

    if let Some(path) = parse_absolute(&text, default_drive) {
        return Some(path);
    }

    // Resolve relative paths against a Windows working directory when one is
    // supplied, so `..\..` cannot step out of the profile unnoticed.
    if let Some(working_dir) = &ctx.working_dir {
        let working_text = working_dir.to_string_lossy();
        let working_text = strip_namespace(&working_text);
        if let Some(mut base) = parse_absolute(&working_text, default_drive) {
            if looks_drive_relative(&text) {
                return None;
            }
            for part in text.split(['/', '\\']) {
                apply_component(&mut base.components, part);
            }
            return Some(base);
        }
    }

    None
}

fn expand_prefixes(raw: &str, ctx: &crate::RiskContext) -> String {
    let text = if raw == "~" {
        home_text(ctx)
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        format!("{}\\{rest}", home_text(ctx))
    } else {
        raw.to_string()
    };
    expand_env_vars(&text, ctx)
}

fn expand_env_vars(text: &str, ctx: &crate::RiskContext) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        if rest.starts_with('%') {
            if let Some(end) = rest[1..].find('%') {
                let name = &rest[1..1 + end];
                if let Some(value) = env_value(name, ctx) {
                    out.push_str(&value);
                    index += end + 2;
                    continue;
                }
            }
        } else if rest.starts_with('$') {
            if let Some((value, consumed)) = expand_dollar_expr(rest, ctx) {
                out.push_str(&value);
                index += consumed;
                continue;
            }
        }

        let ch = rest.chars().next().expect("index is within the string");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn expand_dollar_expr(text: &str, ctx: &crate::RiskContext) -> Option<(String, usize)> {
    if let Some(rest) = strip_prefix_ci(text, "$env:") {
        let end = rest
            .find(|c: char| !is_env_name_char(c))
            .unwrap_or(rest.len());
        if end > 0
            && let Some(value) = env_value(&rest[..end], ctx)
        {
            return Some((value, 5 + end));
        }
        return None;
    }

    if let Some(rest) = text.strip_prefix("${") {
        let end = rest.find('}')?;
        let inner = &rest[..end];
        let name = if let Some(name) = strip_prefix_ci(inner, "env:") {
            name
        } else {
            inner
        };
        if let Some(value) = env_value(name, ctx) {
            return Some((value, 3 + end));
        }
        return None;
    }

    if let Some(rest) = text.strip_prefix('$') {
        let end = rest
            .find(|c: char| !is_env_name_char(c))
            .unwrap_or(rest.len());
        if end > 0
            && let Some(value) = env_value(&rest[..end], ctx)
        {
            return Some((value, 1 + end));
        }
    }
    None
}

fn is_env_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')')
}

fn env_value(name: &str, ctx: &crate::RiskContext) -> Option<String> {
    let key = name.to_ascii_lowercase();
    let drive = home_drive(ctx).to_ascii_uppercase();
    match key.as_str() {
        "userprofile" | "home" => Some(home_text(ctx)),
        "appdata" => Some(format!("{}\\AppData\\Roaming", home_text(ctx))),
        "localappdata" => Some(format!("{}\\AppData\\Local", home_text(ctx))),
        "systemroot" | "windir" => Some(format!("{drive}:\\Windows")),
        "systemdrive" | "homedrive" => Some(format!("{drive}:")),
        "programfiles" => Some(format!("{drive}:\\Program Files")),
        "programfiles(x86)" => Some(format!("{drive}:\\Program Files (x86)")),
        "programdata" | "allusersprofile" => Some(format!("{drive}:\\ProgramData")),
        "public" => Some(format!("{drive}:\\Users\\Public")),
        "rayu_scratch_dir" => ctx
            .scratch_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().into_owned()),
        _ => None,
    }
}

fn home_text(ctx: &crate::RiskContext) -> String {
    if let Some(home) = &ctx.home_dir {
        let home = home.to_string_lossy();
        if looks_windows_rooted(&home) {
            return home.into_owned();
        }
    }
    format!(
        "{}:\\Users\\__profile__",
        home_drive(ctx).to_ascii_uppercase()
    )
}

fn windows_home_path(ctx: &crate::RiskContext) -> Option<WinPath> {
    let home = ctx.home_dir.as_ref()?.to_string_lossy();
    if !looks_windows_rooted(&home) {
        return None;
    }
    let home = strip_namespace(&home);
    parse_absolute(&home, default_drive(ctx))
}

fn default_drive(ctx: &crate::RiskContext) -> char {
    home_drive(ctx)
}

fn home_drive(ctx: &crate::RiskContext) -> char {
    ctx.home_dir
        .as_ref()
        .and_then(|path| drive_from_text(&path.to_string_lossy()))
        .or_else(|| {
            ctx.working_dir
                .as_ref()
                .and_then(|path| drive_from_text(&path.to_string_lossy()))
        })
        .unwrap_or('c')
}

fn drive_from_text(text: &str) -> Option<char> {
    let stripped = strip_namespace(text);
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some((bytes[0] as char).to_ascii_lowercase())
    } else {
        None
    }
}

fn looks_windows_rooted(text: &str) -> bool {
    let stripped = strip_namespace(text);
    let bytes = stripped.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || stripped.starts_with('\\')
        || stripped.starts_with("//")
}

fn looks_drive_relative(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !bytes
            .get(2)
            .is_none_or(|next| *next == b'/' || *next == b'\\')
}

fn strip_namespace(text: &str) -> String {
    if let Some(rest) = strip_prefix_ci(text, "\\\\?\\unc\\") {
        return format!("\\\\{rest}");
    }
    if let Some(rest) = strip_prefix_ci(text, "//?/unc/") {
        return format!("//{rest}");
    }
    for prefix in ["\\\\?\\", "//?/", "\\\\.\\", "//./", "\\??\\"] {
        if let Some(rest) = strip_prefix_ci(text, prefix) {
            return rest.to_string();
        }
    }
    text.to_string()
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|head| &text[head.len()..])
}

fn parse_absolute(text: &str, default_drive: char) -> Option<WinPath> {
    if let Some(rest) = strip_prefix_ci(text, "\\\\").or_else(|| strip_prefix_ci(text, "//")) {
        return parse_unc(rest);
    }

    if text.starts_with('\\') || text.starts_with('/') {
        let mut components = Vec::new();
        for part in text[1..].split(['/', '\\']) {
            apply_component(&mut components, part);
        }
        return Some(WinPath {
            root: Root::Drive(default_drive),
            components,
        });
    }

    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &text[2..];
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            let mut components = Vec::new();
            for part in rest.split(['/', '\\']) {
                apply_component(&mut components, part);
            }
            return Some(WinPath {
                root: Root::Drive(drive),
                components,
            });
        }
    }

    None
}

fn parse_unc(rest: &str) -> Option<WinPath> {
    let mut parts = rest.split(['/', '\\']).filter(|part| !part.is_empty());
    let server = parts.next()?.to_lowercase();
    let share = parts.next().unwrap_or_default().to_lowercase();
    let mut components = Vec::new();
    for part in parts {
        apply_component(&mut components, part);
    }
    Some(WinPath {
        root: Root::Unc { server, share },
        components,
    })
}

fn apply_component(components: &mut Vec<String>, part: &str) {
    if part.is_empty() || part == "." {
        return;
    }
    if part == ".." {
        components.pop();
        return;
    }
    components.push(part.to_lowercase());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RiskContext;
    use std::path::PathBuf;

    fn ctx() -> RiskContext {
        RiskContext {
            working_dir: Some(PathBuf::from(r"C:\Users\u\proj")),
            home_dir: Some(PathBuf::from(r"C:\Users\u")),
            scratch_dir: None,
        }
    }

    #[test]
    fn roots_and_system_directories_are_protected() {
        let ctx = ctx();
        for path in [
            r"C:\",
            "c:/",
            r"\\?\C:\",
            r"C:",
            r"\",
            r"C:\Windows",
            r"c:\windows\system32\drivers",
            r"C:\Program Files\App",
            r"C:\Program Files (x86)\App",
            r"C:\ProgramData",
            r"C:\Users",
            r"C:\Users\u",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
    }

    #[test]
    fn ordinary_windows_paths_and_prefix_lookalikes_are_not_protected() {
        let ctx = ctx();
        for path in [
            r"C:\Users\u\proj",
            r"C:\Users\u\proj\target",
            r"C:\Users\u\Documents\draft.md",
            r"C:\Users\u\.config\app\settings.toml",
            r"C:\Users\u\.ssh2\key",
            r"C:\Users\user2\proj",
            r"C:\WindowsOld\file",
            r"C:\Users\u\AppData\Local\Temp\build",
        ] {
            assert!(!protected(path, &ctx), "{path} must not be protected");
        }
    }

    #[test]
    fn profile_credentials_and_config_roots_are_protected() {
        let ctx = ctx();
        for path in [
            r"C:\Users\u\.ssh",
            r"C:\Users\u\.ssh\id_ed25519",
            r"C:\Users\u\.aws\credentials",
            r"C:\Users\u\Documents",
            r"C:\Users\u\Desktop",
            r"C:\Users\u\.rayu",
            r"C:\Users\u\AppData\Roaming",
            r"C:\Users\u\AppData\Local",
            r"C:\Users\u\AppData\Roaming\Microsoft\Credentials\file",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
    }

    #[test]
    fn normalization_handles_dots_separators_and_traversal() {
        let ctx = ctx();
        for path in [
            r"C:\Users\u\proj\..",
            r"C:\Users\u\..\u",
            r"C:\Users\u\proj\..\Documents",
            r"C:\Users\u\proj\..\..\..",
            r"C:\Users\u\Documents\..",
            r"C:\Windows\System32\..\..",
            r"C:\Users\u\\\.ssh\id_rsa",
            r"\\?\C:\Windows\System32",
            r"\\.\C:\Windows",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
    }

    #[test]
    fn environment_placeholders_are_case_insensitive_and_exact() {
        let ctx = ctx();
        for path in [
            r"%USERPROFILE%",
            r"%userprofile%\Documents",
            r"%USERPROFILE%\.ssh\id_rsa",
            r"%APPDATA%",
            r"%appdata%\Microsoft\Credentials\file",
            r"%SystemRoot%",
            r"%SystemRoot%\System32\file",
            r"$env:USERPROFILE",
            r"${env:APPDATA}",
            r"$USERPROFILE\.aws\credentials",
            r"~\Documents",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
        for path in [
            r"%USERPROFILE%\proj\target",
            r"%USERPROFILE%_BACKUP\file",
            r"%APPDATA%_OTHER\file",
            r"$env:USERPROFILE_BACKUP\file",
        ] {
            assert!(!protected(path, &ctx), "{path} must not be protected");
        }
    }

    #[test]
    fn unc_share_roots_and_admin_drive_shares_are_protected() {
        let ctx = ctx();
        for path in [
            r"\\server\share",
            r"\\SERVER\SHARE\",
            r"//server/share",
            r"\\?\UNC\server\share",
            r"\\localhost\C$\Windows\System32",
            r"\\localhost\c$\Users\u\.ssh\id_rsa",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
        for path in [r"\\server\share\proj", r"\\server\share\proj\target"] {
            assert!(!protected(path, &ctx), "{path} must not be protected");
        }
    }

    #[test]
    fn missing_context_still_protects_windows_roots_and_generic_profiles() {
        let ctx = RiskContext::default();
        for path in [
            r"C:\Windows",
            r"%USERPROFILE%",
            r"%APPDATA%",
            r"C:\Users\anyone",
            r"C:\Users\anyone\AppData\Roaming",
            r"C:\Users\anyone\.ssh\id_rsa",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
        assert!(!protected(r"C:\Users\anyone\proj\target", &ctx));
    }

    #[test]
    fn scratch_placeholders_expand_before_protected_path_normalization() {
        let ctx = RiskContext {
            working_dir: Some(PathBuf::from(r"C:\Users\u\proj")),
            home_dir: Some(PathBuf::from(r"C:\Users\u")),
            scratch_dir: Some(PathBuf::from(r"C:\scratch")),
        };
        for path in [
            r"%RAYU_SCRATCH_DIR%\..\Windows",
            r"$env:RAYU_SCRATCH_DIR\..\Windows\System32",
            r"C:\scratch\..\Users\u\.ssh\id_rsa",
        ] {
            assert!(protected(path, &ctx), "{path} must be protected");
        }
        assert!(!protected(r"%RAYU_SCRATCH_DIR%\work", &ctx));
    }

    #[test]
    fn bounds_use_normalized_components_and_shared_expansion() {
        let ctx = RiskContext {
            working_dir: Some(PathBuf::from(r"C:\Users\u\proj")),
            home_dir: Some(PathBuf::from(r"C:\Users\u")),
            scratch_dir: Some(PathBuf::from(r"C:\scratch")),
        };
        assert!(path_within(r"%RAYU_SCRATCH_DIR%\work", r"C:\scratch", &ctx));
        assert!(path_within(
            r"$USERPROFILE\proj\target",
            r"C:\Users\u\proj",
            &ctx
        ));
        assert!(!path_within(
            r"%RAYU_SCRATCH_DIR%\..\scratch-other",
            r"C:\scratch",
            &ctx
        ));
        assert!(!path_within(
            r"C:\Users\u\proj2\target",
            r"C:\Users\u\proj",
            &ctx
        ));
        assert!(!path_within(
            r"C:\Users\u\proj\..\proj2",
            r"C:\Users\u\proj",
            &ctx
        ));
    }
}
