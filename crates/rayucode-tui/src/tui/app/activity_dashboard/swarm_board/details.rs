//! What a tool is about to do, as Markdown to read before saying yes.

use serde_json::Value;

/// Longer inputs are cut. Nobody reads more before an answer.
const MOST_BYTES: usize = 12 * 1024;

fn text<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let found = keys.iter().find_map(|key| input.get(key)?.as_str());
    found.filter(|text| !text.trim().is_empty())
}

/// A fence longer than any in `code`.
fn block(language: &str, code: &str) -> String {
    let mut end = code.len().min(MOST_BYTES);
    while !code.is_char_boundary(end) {
        end -= 1;
    }
    let cut = if end < code.len() { "\n…" } else { "" };
    let code = code[..end].trim_end();
    let mut fence = "```".to_string();
    while code.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}{language}\n{code}{cut}\n{fence}")
}

/// The part of a path after the last dot, for colors.
fn language(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((_, ending)) if ending.chars().all(char::is_alphanumeric) => ending,
        _ => "",
    }
}

fn change(old: &str, new: &str) -> String {
    let marked = |mark: char, text: &str| -> Vec<String> {
        text.lines().map(|line| format!("{mark}{line}")).collect()
    };
    let mut lines = marked('-', old);
    lines.extend(marked('+', new));
    block("diff", &lines.join("\n"))
}

/// The input of `tool`: the whole command, the change of a file, or all fields.
pub(in crate::tui::app) fn input_markdown(tool: &str, input: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(intent) = text(input, &["intent"]) {
        parts.push(intent.trim().to_string());
    }
    let path = text(
        input,
        &["file_path", "notebook_path", "path", "target_path"],
    );
    if let Some(command) = text(input, &["command", "cmd"]) {
        parts.push(block("sh", command));
        if let Some(folder) = text(input, &["cwd", "workdir", "working_dir"]) {
            parts.push(format!("In `{folder}`"));
        }
        return parts.join("\n\n");
    }
    if let Some(path) = path {
        parts.push(format!("**{path}**"));
    }
    let changes = input.get("edits").and_then(Value::as_array);
    let one = std::slice::from_ref(input);
    let mut shown = false;
    for edit in changes.map_or(one, Vec::as_slice) {
        let old = text(edit, &["old_string", "old_text", "old"]);
        let new = text(edit, &["new_string", "new_text", "new", "new_source"]);
        if old.is_some() || new.is_some() {
            parts.push(change(old.unwrap_or(""), new.unwrap_or("")));
            shown = true;
        }
    }
    if let Some(content) = text(input, &["content", "patch_text", "patch"]) {
        parts.push(block(language(path.unwrap_or("")), content));
        shown = true;
    }
    if let Some(url) = text(input, &["url"]) {
        parts.push(url.to_string());
        shown = true;
    }
    if !shown {
        let mut fields = input.clone();
        if let Some(fields) = fields.as_object_mut() {
            fields.retain(|key, _| {
                !matches!(key.as_str(), "intent" | "accept_large_output")
                    && !(path.is_some() && key.ends_with("path"))
            });
            if !fields.is_empty() {
                parts.push(format!("`{tool}`"));
            }
        }
        if fields.as_object().is_some_and(|fields| !fields.is_empty()) {
            parts.push(block("json", &format!("{fields:#}")));
        }
    }
    parts.join("\n\n")
}
