//! Fast, bounded symbol-outline scanner for unread tail lines of large text files.
//!
//! When an agent issues an un-offset, un-limited `read` on a large file, returning
//! a compact index of top-level declarations beyond the delivered window lets it
//! jump directly to the target symbol with `read(start_line=..., limit=...)`
//! instead of paging blindly through hundreds of intermediate lines.

use std::path::Path;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Maximum unread bytes scanned for remainder symbols (~<1 ms on local SSD).
const MAX_OUTLINE_SCAN_BYTES: usize = 256 * 1024;
/// Maximum unread lines scanned for remainder symbols.
const MAX_OUTLINE_SCAN_LINES: usize = 8_000;
/// Maximum symbols returned in the compact continuation footer.
const MAX_OUTLINE_SYMBOLS: usize = 24;
/// Cap per-line buffer during outline scanning so minified lines never allocate unboundedly.
const OUTLINE_LINE_CAPTURE_LIMIT: usize = 512;
/// Maximum characters kept for a single symbol label.
const MAX_SYMBOL_LABEL_CHARS: usize = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RemainingOutline {
    pub(super) entries: Vec<(usize, String)>,
    pub(super) omitted_symbols: usize,
}

impl RemainingOutline {
    pub(super) fn format_footer_line(&self) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let mut parts = Vec::with_capacity(self.entries.len());
        for (line_num, label) in &self.entries {
            parts.push(format!("L{line_num} {label}"));
        }
        let suffix = if self.omitted_symbols > 0 {
            format!(" (+{} more)", self.omitted_symbols)
        } else {
            String::new()
        };
        Some(format!(
            "Symbols later in file: {}{suffix} — use read(start_line=..., limit=...) to jump directly.\n",
            parts.join(", ")
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutlineKind {
    Rust,
    JsTs,
    Python,
    Go,
    Markdown,
    GenericCode,
}

fn classify_path(path: &Path) -> OutlineKind {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("rs") => OutlineKind::Rust,
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs") => OutlineKind::JsTs,
        Some("py" | "pyi") => OutlineKind::Python,
        Some("go") => OutlineKind::Go,
        Some("md" | "markdown" | "mdx") => OutlineKind::Markdown,
        _ => OutlineKind::GenericCode,
    }
}

/// Scan the unread remainder of `reader` starting at 1-based line `next_line_1based`,
/// bounded in both bytes and lines so large or minified files stay fast and O(1) memory.
pub(super) async fn scan_remaining_symbols<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    path: &Path,
    next_line_1based: usize,
) -> std::io::Result<RemainingOutline> {
    let kind = classify_path(path);
    let mut entries: Vec<(usize, String)> = Vec::new();
    let mut omitted_symbols = 0usize;
    let mut bytes_scanned = 0usize;
    let mut lines_scanned = 0usize;
    let mut line_num = next_line_1based;
    let mut buf = Vec::with_capacity(256);

    while bytes_scanned < MAX_OUTLINE_SCAN_BYTES && lines_scanned < MAX_OUTLINE_SCAN_LINES {
        let consumed = read_capped_line(reader, &mut buf).await?;
        if consumed == 0 {
            break;
        }
        bytes_scanned = bytes_scanned.saturating_add(consumed);
        lines_scanned += 1;

        if let Ok(raw) = std::str::from_utf8(&buf) {
            let line = raw
                .strip_suffix("\r\n")
                .or_else(|| raw.strip_suffix('\n'))
                .unwrap_or(raw);
            if let Some(label) = extract_symbol_label(line, kind) {
                if entries.len() < MAX_OUTLINE_SYMBOLS {
                    entries.push((line_num, label));
                } else {
                    omitted_symbols += 1;
                }
            }
        }
        line_num = line_num.saturating_add(1);
    }

    Ok(RemainingOutline {
        entries,
        omitted_symbols,
    })
}

async fn read_capped_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<usize> {
    buf.clear();
    let mut total_consumed = 0usize;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(total_consumed);
        }
        if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            let take_len = nl + 1;
            let room = OUTLINE_LINE_CAPTURE_LIMIT.saturating_sub(buf.len());
            let copy_len = take_len.min(room);
            if copy_len > 0 {
                buf.extend_from_slice(&chunk[..copy_len]);
            }
            reader.consume(take_len);
            total_consumed = total_consumed.saturating_add(take_len);
            return Ok(total_consumed);
        }
        let chunk_len = chunk.len();
        let room = OUTLINE_LINE_CAPTURE_LIMIT.saturating_sub(buf.len());
        let copy_len = chunk_len.min(room);
        if copy_len > 0 {
            buf.extend_from_slice(&chunk[..copy_len]);
        }
        reader.consume(chunk_len);
        total_consumed = total_consumed.saturating_add(chunk_len);
    }
}

fn extract_symbol_label(line: &str, kind: OutlineKind) -> Option<String> {
    if line.is_empty() {
        return None;
    }
    if kind == OutlineKind::Markdown {
        let trimmed = line.trim_start();
        if (trimmed.starts_with("## ") || trimmed.starts_with("### ")) && trimmed.len() > 4 {
            return Some(clip_label(trimmed));
        }
        return None;
    }

    let indent = leading_indent(line);
    if indent > 4 {
        return None;
    }
    let trimmed = line.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || trimmed.starts_with('#')
        || trimmed.starts_with('@')
    {
        return None;
    }

    match kind {
        OutlineKind::Rust => extract_rust_symbol(trimmed, indent),
        OutlineKind::JsTs => extract_jsts_symbol(trimmed),
        OutlineKind::Python => extract_python_symbol(trimmed),
        OutlineKind::Go => extract_go_symbol(trimmed),
        OutlineKind::GenericCode => extract_rust_symbol(trimmed, indent)
            .or_else(|| extract_jsts_symbol(trimmed))
            .or_else(|| extract_python_symbol(trimmed))
            .or_else(|| extract_go_symbol(trimmed)),
        OutlineKind::Markdown => None,
    }
}

fn leading_indent(line: &str) -> usize {
    let mut count = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => count += 1,
            b'\t' => count += 4,
            _ => break,
        }
    }
    count
}

fn extract_rust_symbol(trimmed: &str, indent: usize) -> Option<String> {
    let mut rest = trimmed;
    let is_pub = if let Some(after) = rest.strip_prefix("pub") {
        if let Some(after_space) = after.strip_prefix(' ') {
            rest = after_space.trim_start();
            true
        } else if let Some(after_paren) = after.strip_prefix('(') {
            if let Some(close) = after_paren.find(')') {
                rest = after_paren[close + 1..].trim_start();
                true
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    // Strip leading qualifiers (`default`, `unsafe`, `async`, `const` before `fn`).
    loop {
        if let Some(after) = rest.strip_prefix("default ") {
            rest = after.trim_start();
        } else if let Some(after) = rest.strip_prefix("unsafe ") {
            rest = after.trim_start();
        } else if let Some(after) = rest.strip_prefix("async ") {
            rest = after.trim_start();
        } else if rest.starts_with("const fn ") || rest.starts_with("const unsafe fn ") {
            rest = rest.strip_prefix("const ")?.trim_start();
        } else {
            break;
        }
    }

    let prefix = if is_pub { "pub " } else { "" };

    for kw in ["fn ", "struct ", "enum ", "trait ", "mod ", "type "] {
        if let Some(after) = rest.strip_prefix(kw) {
            let ident = take_ident(after)?;
            return Some(clip_label(&format!("{prefix}{} {ident}", kw.trim())));
        }
    }
    if let Some(after) = rest.strip_prefix("const ") {
        if indent == 0 || is_pub {
            let ident = take_ident(after)?;
            return Some(clip_label(&format!("{prefix}const {ident}")));
        }
        return None;
    }
    if let Some(after) = rest.strip_prefix("static ") {
        if indent == 0 || is_pub {
            let after_mut = after.strip_prefix("mut ").unwrap_or(after);
            let ident = take_ident(after_mut)?;
            return Some(clip_label(&format!("{prefix}static {ident}")));
        }
        return None;
    }
    if (rest.starts_with("impl ") || rest.starts_with("impl<")) && indent == 0 {
        let header = rest
            .split('{')
            .next()
            .unwrap_or(rest)
            .split(" where")
            .next()
            .unwrap_or(rest)
            .trim();
        if header.len() > 5 {
            return Some(clip_label(header));
        }
    }
    if let Some(after) = rest.strip_prefix("macro_rules! ")
        && indent == 0
    {
        let ident = take_ident(after)?;
        return Some(clip_label(&format!("macro {ident}")));
    }
    None
}

fn extract_jsts_symbol(trimmed: &str) -> Option<String> {
    let mut rest = trimmed;
    let exported = if let Some(after) = rest.strip_prefix("export ") {
        rest = after.trim_start();
        true
    } else {
        false
    };
    if let Some(after) = rest.strip_prefix("default ") {
        rest = after.trim_start();
    }
    if let Some(after) = rest.strip_prefix("declare ") {
        rest = after.trim_start();
    }
    if let Some(after) = rest.strip_prefix("abstract ") {
        rest = after.trim_start();
    }
    if let Some(after) = rest.strip_prefix("async ") {
        rest = after.trim_start();
    }

    let prefix = if exported { "export " } else { "" };
    for kw in ["function ", "class ", "interface ", "type ", "enum "] {
        if let Some(after) = rest.strip_prefix(kw) {
            let ident = take_ident(after)?;
            return Some(clip_label(&format!("{prefix}{} {ident}", kw.trim())));
        }
    }
    if exported && let Some(after) = rest.strip_prefix("const ") {
        let ident = take_ident(after)?;
        return Some(clip_label(&format!("export const {ident}")));
    }
    None
}

fn extract_python_symbol(trimmed: &str) -> Option<String> {
    let (kw, after) = if let Some(after) = trimmed.strip_prefix("async def ") {
        ("async def", after)
    } else if let Some(after) = trimmed.strip_prefix("def ") {
        ("def", after)
    } else if let Some(after) = trimmed.strip_prefix("class ") {
        ("class", after)
    } else {
        return None;
    };
    let ident = take_ident(after)?;
    Some(clip_label(&format!("{kw} {ident}")))
}

fn extract_go_symbol(trimmed: &str) -> Option<String> {
    if let Some(after) = trimmed.strip_prefix("func ") {
        let after = after.trim_start();
        if let Some(after_recv) = after.strip_prefix('(') {
            let close = after_recv.find(')')?;
            let method_part = after_recv[close + 1..].trim_start();
            let ident = take_ident(method_part)?;
            return Some(clip_label(&format!("func {ident}")));
        }
        let ident = take_ident(after)?;
        return Some(clip_label(&format!("func {ident}")));
    }
    if let Some(after) = trimmed.strip_prefix("type ") {
        let ident = take_ident(after)?;
        return Some(clip_label(&format!("type {ident}")));
    }
    None
}

fn take_ident(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let ident = &s[..end];
    if ident.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    Some(ident)
}

fn clip_label(label: &str) -> String {
    if label.chars().count() <= MAX_SYMBOL_LABEL_CHARS {
        return label.to_string();
    }
    let mut clipped: String = label.chars().take(MAX_SYMBOL_LABEL_CHARS - 1).collect();
    clipped.push('…');
    clipped
}
