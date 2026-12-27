//! Times and tools in plain words.

/// "11s", "1m 40s", "2h 05m"
pub(super) fn short_time(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// "45 s", "2 min", "1 h 5 min"
pub(super) fn long_time(secs: u64) -> String {
    match (secs + 30) / 60 {
        _ if secs < 60 => format!("{secs} s"),
        minutes @ ..60 => format!("{minutes} min"),
        minutes if minutes % 60 == 0 => format!("{} h", minutes / 60),
        minutes => format!("{} h {} min", minutes / 60, minutes % 60),
    }
}

/// "just now", "2 min ago"
pub(super) fn ago(then_ms: u64, now_ms: u64) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    if secs < 10 {
        "just now".to_string()
    } else {
        format!("{} ago", long_time(secs))
    }
}

/// One line without control characters.
pub(super) fn one_line(text: &str) -> String {
    let words = text
        .split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

/// Why something failed, without the number that only support can use.
pub(super) fn reason(text: &str) -> String {
    let text = one_line(text);
    let end = ["request_id", "request id", "Request ID"]
        .iter()
        .find_map(|mark| text.find(mark))
        .unwrap_or(text.len());
    let short = text[..end].trim_end_matches([' ', '(', '[', ',', ';', '·', '-']);
    if short.is_empty() {
        text
    } else {
        short.to_string()
    }
}

/// "Build the login page. Work only on this part." says enough with its first
/// sentence.
pub(super) fn first_sentence(text: &str) -> String {
    let text = one_line(text);
    let end = text
        .match_indices(['.', '!', '?', '។'])
        .map(|(at, mark)| (at, at + mark.len()))
        .find(|(at, next)| *at >= 8 && text[*next..].starts_with([' ', '\u{200b}']))
        .map_or(text.len(), |(at, _)| at);
    text[..end].trim_end_matches('.').to_string()
}

/// A path as people say it: inside the project, and not longer than needed.
fn short_path(path: &str, project: Option<&str>) -> String {
    const LONG: usize = 48;
    let path = one_line(path);
    let inside = project
        .map(|project| project.trim_end_matches('/'))
        .filter(|project| !project.is_empty())
        .and_then(|project| path.strip_prefix(project)?.strip_prefix('/'));
    let path = inside.unwrap_or(&path);
    if path.chars().count() <= LONG {
        return path.to_string();
    }
    let mut end = path.rsplitn(3, '/');
    match (end.next(), end.next()) {
        (Some(name), Some(folder)) => format!("…/{folder}/{name}"),
        _ => path.to_string(),
    }
}

/// "Run the tests" goes on after a colon as "run the tests".
fn after_colon(text: &str) -> String {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(first), Some(second)) if !second.is_uppercase() => {
            first.to_lowercase().chain(text.chars().skip(1)).collect()
        }
        _ => text.to_string(),
    }
}

/// What a running tool does: "reading README.md".
pub(super) fn tool_words(
    tool: &str,
    intent: Option<&str>,
    target: Option<&str>,
    project: Option<&str>,
) -> String {
    let intent = intent.map(one_line).filter(|intent| !intent.is_empty());
    let target = target.map(one_line).filter(|target| !target.is_empty());
    let file = |verb: &str, any: &str| match &target {
        Some(target) => format!("{verb} {}", short_path(target, project)),
        None => format!("{verb} {any}"),
    };
    let what = |verb: &str, any: &str| match &target {
        Some(target) => format!("{verb} {target}"),
        None => format!("{verb} {any}"),
    };
    let tool = tool.strip_prefix("functions.").unwrap_or(tool);
    match tool {
        "read" => file("reading", "a file"),
        "write" => file("writing", "a file"),
        "edit" | "multiedit" | "apply_patch" | "patch" | "notebook_edit" => {
            file("changing", "files")
        }
        "bash" | "shell" | "run_command" => match intent {
            Some(intent) => format!("running: {}", after_colon(&intent)),
            None => what("running", "a command"),
        },
        "agentgrep" | "grep" | "glob" => what("searching for", "something in the code"),
        "session_search" | "conversation_search" => "searching old chats".to_string(),
        "webfetch" | "open" => what("opening", "a page"),
        "websearch" => what("searching the web for", "something"),
        "browser" => "using the browser".to_string(),
        "todo" => "updating its tasks".to_string(),
        "memory" => "looking into its memory".to_string(),
        "ask_user_question" => "asks you a question".to_string(),
        "batch" => "doing several steps at once".to_string(),
        "bg" => "watching a task in the background".to_string(),
        "swarm" => intent.map_or_else(
            || "talking to other agents".to_string(),
            |intent| after_colon(&intent),
        ),
        _ => {
            if let Some(intent) = intent {
                return format!("working: {}", after_colon(&intent));
            }
            let name = tool.strip_prefix("mcp__").unwrap_or(tool);
            format!("using {}", name.replace("__", " ").replace('_', " "))
        }
    }
}

/// The first line of a message without its Markdown.
pub(super) fn first_line(markdown: &str) -> String {
    let mut in_code = false;
    for line in markdown.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        let plain = if in_code { one_line(line) } else { plain(line) };
        if plain.chars().any(char::is_alphanumeric) {
            return plain;
        }
    }
    one_line(markdown)
}

/// `**Done.** See [the page](https://…)` is "Done. See the page".
fn plain(line: &str) -> String {
    let line = line.trim_start_matches(['#', '>', ' ']);
    let line = ["- [ ] ", "- [x] ", "- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| line.strip_prefix(bullet))
        .unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(ch) = rest.chars().next() {
        if ch == '['
            && let Some((text, after)) = rest[1..].split_once("](")
            && !text.contains(['[', ']'])
            && let Some(end) = after.find(')')
        {
            out.push_str(text);
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("**").or_else(|| rest.strip_prefix("__")) {
            rest = after;
            continue;
        }
        // A single star or tick next to a letter is emphasis or code.
        if !matches!(ch, '`' | '*') || rest.starts_with("* ") {
            out.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    one_line(&out)
}
