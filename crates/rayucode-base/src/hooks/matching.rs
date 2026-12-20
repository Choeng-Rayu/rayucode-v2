use super::HookEvent;
use serde_json::Value;

fn normalize_match_path(path: &str, working_dir: Option<&str>) -> String {
    let normalized = path.trim().replace('\\', "/");
    if let Some(wd) = working_dir {
        let wd_norm = wd.trim().replace('\\', "/");
        let wd_prefix = wd_norm.trim_end_matches('/');
        if let Some(rest) = normalized.strip_prefix(wd_prefix)
            && let Some(stripped) = rest.strip_prefix('/')
        {
            return stripped.to_string();
        }
    }
    normalized
        .strip_prefix("./")
        .unwrap_or(&normalized)
        .to_string()
}

/// Glob matcher supporting `*` (within segment), `**` (across segments), and `?`
/// in deterministic $O(|pat| \times |txt|)$ time (safe against repeated `**`).
pub fn hook_glob_matches(pattern: &str, candidate: &str) -> bool {
    let pat: Vec<char> = pattern.trim().replace('\\', "/").chars().collect();
    let txt: Vec<char> = candidate.trim().replace('\\', "/").chars().collect();
    let plen = pat.len();
    let tlen = txt.len();
    let mut dp = vec![vec![false; tlen + 1]; plen + 1];
    dp[plen][tlen] = true;

    let mut pi = plen;
    while pi > 0 {
        pi -= 1;
        let is_double = pat[pi] == '*' && pi + 1 < plen && pat[pi + 1] == '*';
        if is_double {
            // Skip past consecutive `*` and optional trailing `/`.
            let mut next_pi = pi;
            while next_pi < plen && pat[next_pi] == '*' {
                next_pi += 1;
            }
            let after_slash = if next_pi < plen && pat[next_pi] == '/' {
                next_pi + 1
            } else {
                next_pi
            };
            for ti in (0..=tlen).rev() {
                dp[pi][ti] =
                    dp[after_slash][ti] || dp[next_pi][ti] || (ti < tlen && dp[pi][ti + 1]);
            }
        } else if pat[pi] == '*' {
            for ti in (0..=tlen).rev() {
                dp[pi][ti] = dp[pi + 1][ti] || (ti < tlen && txt[ti] != '/' && dp[pi][ti + 1]);
            }
        } else if pat[pi] == '?' {
            for ti in 0..tlen {
                if txt[ti] != '/' {
                    dp[pi][ti] = dp[pi + 1][ti + 1];
                }
            }
        } else {
            for ti in 0..tlen {
                if pat[pi] == txt[ti] {
                    dp[pi][ti] = dp[pi + 1][ti + 1];
                }
            }
        }
    }
    dp[0][0]
}

pub(super) fn extract_paths_from_tool_input(
    value: &Value,
    working_dir: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let norm = normalize_match_path(raw, working_dir);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    };
    if let Some(obj) = value.as_object() {
        for key in [
            "file_path",
            "path",
            "old_path",
            "new_path",
            "target_path",
            "file",
        ] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                push(s);
            }
        }
        if let Some(arr) = obj.get("files").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push(s);
                }
            }
        }
        for key in ["patch_text", "patch"] {
            if let Some(patch_str) = obj.get(key).and_then(Value::as_str) {
                for line in patch_str.lines() {
                    let trimmed = line.trim();
                    for prefix in [
                        "*** Update File: ",
                        "*** Add File: ",
                        "*** Delete File: ",
                        "*** Move to: ",
                    ] {
                        if let Some(p) = trimmed.strip_prefix(prefix) {
                            push(p);
                        }
                    }
                    if let Some(rest) = line.strip_prefix("+++ ") {
                        let raw = rest.split('\t').next().unwrap_or(rest).trim();
                        let candidate = raw.strip_prefix("b/").unwrap_or(raw);
                        if candidate != "/dev/null" {
                            push(candidate);
                        }
                    }
                }
            }
        }
    }
    out
}

pub(super) fn extract_paths_from_event(event: &HookEvent) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in &event.fields {
        if *k == "TOUCHED_PATHS" {
            for part in v.split([',', '\n']) {
                let norm = normalize_match_path(part, event.cwd.as_deref());
                if !norm.is_empty() && !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }
    out
}

pub(super) fn entry_matches_tool_call(
    entry: &crate::config::HookEntry,
    tool_name: &str,
    touched_paths: &[String],
) -> bool {
    let tools = entry.tools();
    if !tools.is_empty()
        && !tools
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(tool_name.trim()) || t.trim() == "*")
    {
        return false;
    }
    let paths = entry.paths();
    if !paths.is_empty() {
        if touched_paths.is_empty() {
            return false;
        }
        let matched = touched_paths.iter().any(|candidate| {
            paths.iter().any(|pattern| {
                hook_glob_matches(pattern, candidate)
                    || candidate
                        .rsplit('/')
                        .next()
                        .is_some_and(|base| hook_glob_matches(pattern, base))
            })
        });
        if !matched {
            return false;
        }
    }
    true
}
