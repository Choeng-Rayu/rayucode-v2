#![cfg_attr(test, allow(clippy::items_after_test_module))]

mod outline;

use super::{Tool, ToolContext, ToolOutput};
use crate::bus::{Bus, BusEvent, FileOp, FileTouch};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

pub(crate) const DEFAULT_LIMIT: usize = 200;
const MAX_LINE_LEN: usize = 2000;
/// Cap per-line buffering in `read_text_file_bounded` so a single multi-MB
/// minified line never causes unbounded allocation. `+ 4` guarantees that when
/// a line exceeds the cap, the valid UTF-8 prefix before any split multi-byte
/// character is still strictly longer than `MAX_LINE_LEN` and any `\r\n` ending
/// on a `MAX_LINE_LEN`-byte line fits completely inside the buffer.
const LINE_CAPTURE_LIMIT: usize = MAX_LINE_LEN + 4;
/// Soft byte ceiling applied to implicit (fallback-limit) text reads so wide or
/// minified files break cleanly at a line boundary instead of flooding context.
/// Explicit `limit` / `end_line` or `accept_large_output: true` requests bypass
/// this soft cap (and remain bounded by the registry's context guard).
pub(crate) const READ_DEFAULT_MAX_BYTES: usize = 16 * 1024;

pub struct ReadTool;

impl ReadTool {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
struct ReadInput {
    file_path: String,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadRangeStyle {
    OffsetLimit,
    StartEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NormalizedReadRange {
    pub(crate) offset: usize,
    pub(crate) limit: usize,
    pub(crate) style: ReadRangeStyle,
}

impl NormalizedReadRange {
    pub(crate) fn start_line_1based(self) -> usize {
        self.offset.saturating_add(1)
    }

    pub(crate) fn next_offset(self) -> usize {
        self.offset.saturating_add(self.limit)
    }

    pub(crate) fn next_start_line(self) -> usize {
        self.next_offset().saturating_add(1)
    }
}

pub(crate) fn continuation_hint_for_delivered_end(
    style: ReadRangeStyle,
    delivered_end: usize,
) -> String {
    match style {
        ReadRangeStyle::OffsetLimit => format!("offset={delivered_end}"),
        ReadRangeStyle::StartEnd => format!("start_line={}", delivered_end.saturating_add(1)),
    }
}

/// Parse the contiguous 1-based `(first_line, last_line)` actually delivered
/// from the start of a `read` tool output (lines formatted as `{:>5}\t...`).
///
/// Stops at the first non-numbered or non-contiguous line so continuation
/// footers, `[post_tool_feedback]`, or `[pre_tool context]` cannot spoof the
/// delivered range.
pub(crate) fn delivered_read_range_from_output(output: &str) -> Option<(usize, usize)> {
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    for line in output.lines() {
        let Some((prefix, _)) = line.split_once('\t') else {
            break;
        };
        let trimmed = prefix.trim();
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        let Ok(num) = trimmed.parse::<usize>() else {
            break;
        };
        if num == 0 {
            break;
        }
        if let Some(prev) = last {
            if num != prev.saturating_add(1) {
                break;
            }
        } else {
            first = Some(num);
        }
        last = Some(num);
    }
    first.zip(last)
}

/// Shrink a text read at a complete line boundary, using the same continuation
/// and metadata for the parallel budget and the session-wide output guard.
pub(super) fn truncate_numbered_output(
    output: &mut ToolOutput,
    max_bytes: usize,
    reason: &str,
) -> bool {
    const FOOTER_RESERVE_BYTES: usize = 200;
    let preserved_nested = super::nested_instructions::extract_trailing_attached_blocks(output)
        .filter(|footer| footer.len() + 2 + FOOTER_RESERVE_BYTES + 256 <= max_bytes);
    let nested_reserve = preserved_nested
        .as_ref()
        .map_or(0, |footer| footer.len() + 2);
    let Some(range) = output
        .metadata
        .as_mut()
        .and_then(|meta| meta.get_mut("read_range"))
        .filter(|range| range.is_object())
    else {
        return false;
    };
    let style = if range["style"] == "offset" {
        ReadRangeStyle::OffsetLimit
    } else {
        ReadRangeStyle::StartEnd
    };
    let cut = max_bytes
        .saturating_sub(FOOTER_RESERVE_BYTES + nested_reserve)
        .min(output.output.len());
    let cut = output.output.floor_char_boundary(cut);
    let kept = &output.output[..cut];
    let complete = kept.rfind('\n').map_or("", |nl| &kept[..=nl]);
    let Some((first, last)) = delivered_read_range_from_output(complete) else {
        // A partial first line must never look like a successful numbered read.
        let start = range["start_line"].as_u64().unwrap_or(1) as usize;
        let hint = continuation_hint_for_delivered_end(style, start.saturating_sub(1));
        output.output = format!(
            "... [{reason}. No complete lines fit. Retry with {hint} in a separate read.]\n"
        );
        clear_delivery_metadata("read", output);
        return true;
    };
    if range["has_more"] == false && range["end_line"] == last {
        // Only appended feedback was shortened. Keep the original EOF state.
        return false;
    }
    // Even blank source lines carry a number. A blank separator marks the
    // beginning of the old continuation notice or appended hook feedback.
    let body = complete
        .split_once("\n\n")
        .map_or(complete, |(body, _)| body);
    let hint = continuation_hint_for_delivered_end(style, last);
    let mut rendered = format!(
        "{}\n... more lines available ({reason}; showing lines {first}-{last}; use {hint} to continue)\n",
        body.trim_end_matches('\n'),
    );
    if let Some(footer) = preserved_nested {
        rendered.push('\n');
        rendered.push_str(&footer);
    }
    output.output = rendered;
    range["end_line"] = json!(last);
    range["has_more"] = json!(true);
    range["truncated_by_budget"] = json!(true);
    true
}

/// Refused or arbitrarily sliced output can no longer attest to its original
/// ranges. Leave unrelated metadata (e.g. references and pending nested
/// instructions that still need claim settlement) untouched.
pub(crate) fn clear_delivery_metadata(tool_name: &str, output: &mut ToolOutput) {
    if let Some(Value::Object(meta)) = &mut output.metadata {
        match tool_name {
            "read" => {
                meta.remove("read_range");
            }
            "batch" => {
                meta.remove("delivered_reads");
                meta.remove("batch_subcall_exposures");
            }
            _ => {}
        }
    }
}

fn normalize_read_range(params: &ReadInput) -> Result<NormalizedReadRange> {
    normalize_read_range_fields(
        params.start_line,
        params.end_line,
        params.offset,
        params.limit,
    )
}

fn normalize_read_range_fields(
    start_line: Option<usize>,
    end_line: Option<usize>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<NormalizedReadRange> {
    let has_start_end = start_line.is_some() || end_line.is_some();
    let has_mixed_offset = match (start_line, end_line, offset) {
        (Some(start_line), _, Some(offset)) => {
            if start_line == 0 {
                true
            } else {
                offset.checked_add(1) != Some(start_line)
            }
        }
        (None, Some(_), Some(offset)) => offset != 0,
        _ => offset.is_some(),
    };

    if has_start_end && has_mixed_offset {
        return Err(anyhow::anyhow!(
            "Use either start_line/end_line (1-based) or offset (0-based), not both. `limit` may be used with either style."
        ));
    }

    if has_start_end {
        let start_line = start_line.unwrap_or(1);
        if start_line == 0 {
            return Err(anyhow::anyhow!(
                "start_line must be 1 or greater (it is 1-based)."
            ));
        }

        let limit = if let Some(end_line) = end_line {
            if end_line == 0 {
                return Err(anyhow::anyhow!(
                    "end_line must be 1 or greater (it is 1-based)."
                ));
            }
            if end_line < start_line {
                return Err(anyhow::anyhow!(
                    "end_line ({}) must be greater than or equal to start_line ({}).",
                    end_line,
                    start_line
                ));
            }
            end_line - start_line + 1
        } else {
            limit.unwrap_or(DEFAULT_LIMIT)
        };

        return Ok(NormalizedReadRange {
            offset: start_line - 1,
            limit,
            style: ReadRangeStyle::StartEnd,
        });
    }

    let style = if offset.is_some() {
        ReadRangeStyle::OffsetLimit
    } else {
        ReadRangeStyle::StartEnd
    };

    Ok(NormalizedReadRange {
        offset: offset.unwrap_or(0),
        limit: limit.unwrap_or(DEFAULT_LIMIT),
        style,
    })
}

struct BoundedTextRead {
    output: String,
    delivered_start: Option<usize>,
    delivered_end: Option<usize>,
    lines_seen: usize,
    has_more: bool,
    truncated_line_count: usize,
    truncated_by_byte_budget: bool,
    remaining_outline: Option<outline::RemainingOutline>,
}

enum BoundedLine {
    Eof,
    Line { truncated_at_cap: bool },
}

/// Advance `reader` past one `\n`-terminated line (or to EOF) using O(1) memory.
/// Returns `Ok(false)` when EOF was reached before consuming any bytes.
async fn skip_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<bool> {
    let mut saw_any = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(saw_any);
        }
        saw_any = true;
        if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            reader.consume(nl + 1);
            return Ok(true);
        }
        let len = chunk.len();
        reader.consume(len);
    }
}

/// Read one `\n`-terminated line (or to EOF) into `buf`, capping buffered bytes
/// at `LINE_CAPTURE_LIMIT` and draining any remainder in O(1) memory.
async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<BoundedLine> {
    buf.clear();
    let mut saw_any = false;
    let mut truncated_at_cap = false;

    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(if saw_any {
                BoundedLine::Line { truncated_at_cap }
            } else {
                BoundedLine::Eof
            });
        }
        saw_any = true;

        if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            let line_chunk = &chunk[..=nl];
            let room = LINE_CAPTURE_LIMIT.saturating_sub(buf.len());
            if line_chunk.len() <= room {
                buf.extend_from_slice(line_chunk);
            } else {
                if room > 0 {
                    buf.extend_from_slice(&line_chunk[..room]);
                }
                truncated_at_cap = true;
            }
            reader.consume(nl + 1);
            return Ok(BoundedLine::Line { truncated_at_cap });
        }

        let room = LINE_CAPTURE_LIMIT.saturating_sub(buf.len());
        if chunk.len() <= room {
            buf.extend_from_slice(chunk);
        } else {
            if room > 0 {
                buf.extend_from_slice(&chunk[..room]);
            }
            truncated_at_cap = true;
        }
        let len = chunk.len();
        reader.consume(len);
    }
}

async fn read_text_file_bounded(
    path: &Path,
    range: NormalizedReadRange,
    soft_byte_budget: Option<usize>,
    include_remainder_outline: bool,
) -> Result<BoundedTextRead> {
    let file = tokio::fs::File::open(path).await?;
    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let mut buf = Vec::with_capacity(256);
    let mut output = String::with_capacity(range.limit.min(500) * 64);
    let mut lines_seen = 0usize;
    let mut delivered_start: Option<usize> = None;
    let mut delivered_end: Option<usize> = None;
    let mut truncated_line_count = 0usize;
    let mut truncated_by_byte_budget = false;
    let mut has_more = false;
    let mut hit_eof = false;
    let end_exclusive = range.offset.saturating_add(range.limit);

    use std::fmt::Write;
    let mut line_scratch = String::new();

    loop {
        if lines_seen >= end_exclusive {
            break;
        }
        if lines_seen < range.offset {
            if !skip_line(&mut reader).await? {
                hit_eof = true;
                break;
            }
            lines_seen += 1;
            continue;
        }
        let truncated_at_cap = match read_line_bounded(&mut reader, &mut buf).await? {
            BoundedLine::Eof => {
                hit_eof = true;
                break;
            }
            BoundedLine::Line { truncated_at_cap } => truncated_at_cap,
        };
        let line_index = lines_seen;
        lines_seen += 1;

        let raw_line = match std::str::from_utf8(&buf) {
            Ok(s) => s,
            Err(err) if truncated_at_cap && err.error_len().is_none() => {
                // Capture cap split a trailing multi-byte UTF-8 sequence;
                // `LINE_CAPTURE_LIMIT = MAX_LINE_LEN + 4` ensures `valid_up_to`
                // still exceeds `MAX_LINE_LEN`.
                std::str::from_utf8(&buf[..err.valid_up_to()]).map_err(|inner| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("stream did not contain valid UTF-8: {inner}"),
                    )
                })?
            }
            Err(err) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("stream did not contain valid UTF-8: {err}"),
                )
                .into());
            }
        };
        let line = if truncated_at_cap {
            raw_line
        } else {
            raw_line
                .strip_suffix("\r\n")
                .or_else(|| raw_line.strip_suffix('\n'))
                .unwrap_or(raw_line)
        };
        let line_num = line_index + 1;

        line_scratch.clear();
        let line_was_truncated = if truncated_at_cap || line.len() > MAX_LINE_LEN {
            let _ = writeln!(
                line_scratch,
                "{:>5}\t{}...",
                line_num,
                crate::util::truncate_str(line, MAX_LINE_LEN)
            );
            true
        } else {
            let _ = writeln!(line_scratch, "{:>5}\t{}", line_num, line);
            false
        };

        if let Some(budget) = soft_byte_budget
            && delivered_start.is_some()
            && output.len().saturating_add(line_scratch.len()) > budget
        {
            truncated_by_byte_budget = true;
            has_more = true;
            break;
        }

        if line_was_truncated {
            truncated_line_count += 1;
        }
        output.push_str(&line_scratch);
        if delivered_start.is_none() {
            delivered_start = Some(line_num);
        }
        delivered_end = Some(line_num);
    }

    // Bounded O(1)-memory lookahead to detect whether unread bytes remain
    // without allocating or scanning the next (potentially huge) line.
    if !hit_eof && !has_more && !reader.fill_buf().await?.is_empty() {
        has_more = true;
    }

    let remaining_outline = if has_more && include_remainder_outline {
        let next_line_1based = lines_seen.saturating_add(1);
        match outline::scan_remaining_symbols(&mut reader, path, next_line_1based).await {
            Ok(scanned) => Some(scanned),
            Err(err) => {
                crate::logging::debug(&format!(
                    "[tool:read] skipped remaining symbol outline for {}: {}",
                    path.display(),
                    err
                ));
                None
            }
        }
    } else {
        None
    };

    Ok(BoundedTextRead {
        output,
        delivered_start,
        delivered_end,
        lines_seen,
        has_more,
        truncated_line_count,
        truncated_by_byte_budget,
        remaining_outline,
    })
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read a file directly (text, images, PDFs, or Jupyter notebooks). Text output uses 1-based `line\\tcontent` prefixes (omit line numbers in `edit`). Defaults to 200 lines (plus a compact symbol outline of later lines on large files); use targeted `start_line`/`limit` slices (60-120 lines near a known line/symbol, or jump directly to outlined lines) and pass explicit `limit` when you need more. Prefer `read` over `bash` `cat`/`head`/`tail`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["file_path"],
            "properties": {
                "intent": super::intent_schema_property(),
                "file_path": {
                    "type": "string",
                    "description": "Path to a file."
                },
                "start_line": {
                    "type": "integer",
                    "description": "1-based start line for text files."
                },
                "limit": {
                    "type": "integer",
                    "description": "Max text lines to read. Default 200."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let accept_large_output = super::accepts_large_output(&input);
        let params: ReadInput = serde_json::from_value(input)?;
        let explicit_range_size = params.limit.is_some() || params.end_line.is_some();
        let range = normalize_read_range(&params)?;

        let path = ctx.resolve_path(Path::new(&params.file_path));

        // Check if file exists
        if !path.exists() {
            // Try to find similar files
            let suggestions = find_similar_files(&path);
            if suggestions.is_empty() {
                return Err(anyhow::anyhow!("File not found: {}", params.file_path));
            } else {
                return Err(anyhow::anyhow!(
                    "File not found: {}\nDid you mean: {}",
                    params.file_path,
                    suggestions.join(", ")
                ));
            }
        }

        // Check for image files and display in terminal if supported
        if is_image_file(&path) {
            return handle_image_file(&path, &params.file_path);
        }

        // Check for PDF files and extract text
        if is_pdf_file(&path) {
            return handle_pdf_file(&path, &params.file_path);
        }

        // Check for Jupyter notebooks (.ipynb) and return structured cells + outputs + images
        let mut notebook_parse_note: Option<String> = None;
        if is_notebook_file(&path)
            && let Ok(raw_bytes) = tokio::fs::read(&path).await
            && let Ok(raw) = String::from_utf8(raw_bytes)
        {
            match super::notebook::render_notebook_for_read(&raw, &params.file_path) {
                Ok(rendered) => {
                    Bus::global().publish(BusEvent::FileTouch(FileTouch {
                        session_id: ctx.session_id.clone(),
                        path: path.to_path_buf(),
                        op: FileOp::Read,
                        intent: None,
                        summary: Some(format!(
                            "read notebook ({} cells, {})",
                            rendered.cell_count, rendered.language
                        )),
                        detail: None,
                    }));

                    let lines: Vec<&str> = rendered.text.split('\n').collect();
                    let total_lines = lines.len();
                    let start = range.offset.min(total_lines);
                    let end = range.offset.saturating_add(range.limit).min(total_lines);

                    let mut text = if start < end {
                        lines[start..end].join("\n")
                    } else {
                        format!("(empty range: notebook has {total_lines} rendered lines)")
                    };
                    if end < total_lines {
                        let continuation_hint = match range.style {
                            ReadRangeStyle::OffsetLimit => {
                                format!("offset={}", range.next_offset())
                            }
                            ReadRangeStyle::StartEnd => {
                                format!("start_line={}", range.next_start_line())
                            }
                        };
                        text.push_str(&format!(
                            "\n\n... {} more lines (use {} to continue)\n",
                            total_lines - end,
                            continuation_hint
                        ));
                    }

                    let mut out = ToolOutput::new(text).with_title(params.file_path.clone());
                    for image in rendered.images {
                        if image.line_start < end && image.line_end > start {
                            out = out.with_labeled_image(
                                image.media_type,
                                image.base64_data,
                                image.label,
                            );
                        }
                    }
                    return Ok(out);
                }
                Err(err) => {
                    crate::logging::warn(&format!(
                        "[tool:read] falling back to raw text for malformed notebook {}: {}",
                        params.file_path, err
                    ));
                    notebook_parse_note = Some(format!(
                        "\n[Note: could not parse as Jupyter notebook ({err}); showing raw text.]\n"
                    ));
                }
            }
        }

        // Check for binary files
        if is_binary_file(&path) {
            return Ok(ToolOutput::new(format!(
                "Binary file detected: {}\nUse appropriate tools to handle binary files.",
                params.file_path
            )));
        }

        // Read file using a bounded streaming reader (stop after range + O(1)
        // lookahead, with bounded per-line buffering). For implicit default reads
        // on large files, also scan a compact symbol index of unread tail lines.
        let soft_byte_budget =
            (!explicit_range_size && !accept_large_output).then_some(READ_DEFAULT_MAX_BYTES);
        let include_remainder_outline = !explicit_range_size && !accept_large_output;
        let read_result =
            read_text_file_bounded(&path, range, soft_byte_budget, include_remainder_outline)
                .await?;
        let mut output = read_result.output;
        let delivered_start = read_result
            .delivered_start
            .unwrap_or_else(|| range.start_line_1based());
        let delivered_end = read_result.delivered_end.unwrap_or(0);

        let touch_summary = if read_result.delivered_start.is_none() {
            format!(
                "read empty range (file has {} lines)",
                read_result.lines_seen
            )
        } else if read_result.has_more {
            format!("read lines {delivered_start}-{delivered_end}+")
        } else {
            format!(
                "read lines {delivered_start}-{delivered_end} of {}",
                read_result.lines_seen
            )
        };

        // Publish file touch event for swarm coordination
        Bus::global().publish(BusEvent::FileTouch(FileTouch {
            session_id: ctx.session_id.clone(),
            path: path.to_path_buf(),
            op: FileOp::Read,
            intent: None,
            summary: Some(touch_summary),
            detail: None,
        }));

        if read_result.truncated_line_count > 0 || read_result.has_more {
            crate::logging::warn(&format!(
                "[tool:read] returned truncated output for {} in session {} (tool_call={} range={}..{} has_more={} byte_budget_hit={} truncated_lines={})",
                params.file_path,
                ctx.session_id,
                ctx.tool_call_id,
                delivered_start,
                delivered_end,
                read_result.has_more,
                read_result.truncated_by_byte_budget,
                read_result.truncated_line_count
            ));
        }

        // Add continuation metadata based on the actually delivered range
        if read_result.has_more {
            let continuation_anchor = read_result.delivered_end.unwrap_or(range.offset);
            let continuation_hint =
                continuation_hint_for_delivered_end(range.style, continuation_anchor);
            if read_result.truncated_by_byte_budget {
                output.push_str(&format!(
                    "\n... more lines available (default byte budget reached; showing lines {delivered_start}-{delivered_end}; use {continuation_hint} to continue, or pass an explicit limit)\n",
                ));
            } else if read_result.delivered_start.is_some() {
                output.push_str(&format!(
                    "\n... more lines available (showing lines {delivered_start}-{delivered_end}; use {continuation_hint} to continue)\n",
                ));
            } else {
                output.push_str(&format!(
                    "\n... more lines available (use {continuation_hint} to continue)\n",
                ));
            }
            if let Some(outline_line) = read_result
                .remaining_outline
                .as_ref()
                .and_then(outline::RemainingOutline::format_footer_line)
            {
                output.push_str(&outline_line);
            }
        }

        if let Some(note) = notebook_parse_note {
            output.push_str(&note);
        }

        let range_metadata = read_result
            .delivered_start
            .zip(read_result.delivered_end)
            .map(|(start_line, end_line)| {
                json!({
                    "read_range": {
                        "start_line": start_line,
                        "end_line": end_line,
                        "has_more": read_result.has_more,
                        "truncated_by_budget": read_result.truncated_by_byte_budget,
                        "style": match range.style {
                            ReadRangeStyle::OffsetLimit => "offset",
                            ReadRangeStyle::StartEnd => "start_line",
                        },
                    }
                })
            });

        let tool_output = if output.is_empty() {
            if read_result.lines_seen == 0 {
                ToolOutput::new("(empty file)")
            } else {
                ToolOutput::new(format!(
                    "(empty range: file has {} lines)",
                    read_result.lines_seen
                ))
            }
        } else {
            let mut out = ToolOutput::new(output);
            if let Some(meta) = range_metadata {
                out = out.with_metadata(meta);
            }
            out
        };
        Ok(tool_output)
    }
}

#[cfg(test)]
mod tests;

fn is_binary_file(path: &Path) -> bool {
    // Check by extension first (no I/O needed)
    if let Some(ext) = path.extension() {
        let ext = ext.to_string_lossy().to_lowercase();
        let binary_exts = [
            "png", "jpg", "jpeg", "gif", "bmp", "ico", "webp", "zip", "tar", "gz", "bz2", "xz",
            "7z", "rar", "exe", "dll", "so", "dylib", "o", "a", "class", "pyc", "wasm", "mp3",
            "mp4", "avi", "mov", "mkv", "flac", "ogg", "wav",
        ];
        if binary_exts.contains(&ext.as_str()) {
            return true;
        }
    }

    // Read only the first 8KB to check for binary content (not the entire file)
    use std::io::Read;
    if let Ok(mut file) = std::fs::File::open(path) {
        let mut buf = [0u8; 8192];
        if let Ok(n) = file.read(&mut buf)
            && n > 0
        {
            let null_count = buf[..n].iter().filter(|&&b| b == 0).count();
            return null_count > n / 10;
        }
    }

    false
}

fn find_similar_files(path: &Path) -> Vec<String> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let filename = path.file_name().map(|s| s.to_string_lossy().to_lowercase());

    let mut suggestions = Vec::new();

    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if let Some(ref target) = filename {
                // Simple similarity check
                let target_str: &str = target.as_ref();
                if name.contains(target_str) || target_str.contains(&name as &str) {
                    suggestions.push(entry.path().display().to_string());
                    if suggestions.len() >= 3 {
                        break;
                    }
                }
            }
        }
    }

    suggestions
}

/// Check if a file is an image based on extension
fn is_image_file(path: &Path) -> bool {
    if let Some(ext) = path.extension() {
        let ext = ext.to_string_lossy().to_lowercase();
        matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff"
        )
    } else {
        false
    }
}

/// Handle reading an image file: return it base64-encoded for model vision.
/// Clients render the attached image themselves. The server never writes
/// terminal escape sequences, since it may have no terminal (daemon, remote).
fn handle_image_file(path: &Path, file_path: &str) -> Result<ToolOutput> {
    let data = std::fs::read(path)?;
    let file_size = data.len() as u64;

    let dimensions = get_image_dimensions_from_data(&data);

    let dim_str = dimensions
        .map(|(w, h)| format!("{}x{}", w, h))
        .unwrap_or_else(|| "unknown".to_string());

    let size_str = if file_size < 1024 {
        format!("{} bytes", file_size)
    } else if file_size < 1024 * 1024 {
        format!("{:.1} KB", file_size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", file_size as f64 / 1024.0 / 1024.0)
    };

    const MAX_IMAGE_SIZE: u64 = 20 * 1024 * 1024;
    let mut output = if file_size <= MAX_IMAGE_SIZE {
        // Detect the format from the bytes and only ever attach a format every
        // provider accepts. A stored BMP/ICO block used to 400 every later
        // request in the session (#1712).
        match crate::image_normalize::normalize_image_bytes(data) {
            Ok(image) => {
                let converted_note = image
                    .converted_from
                    .map(|format| format!("Converted from {format} to PNG. "))
                    .unwrap_or_default();
                let b64 =
                    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &image.data);
                ToolOutput::new(format!(
                    "Image: {} ({})\nDimensions: {}\n{}Image sent to model for vision analysis.",
                    file_path, size_str, dim_str, converted_note
                ))
                .with_labeled_image(image.media_type, b64, file_path.to_string())
            }
            Err(reason) => ToolOutput::new(format!(
                "Image: {} ({})\nDimensions: {}\nNot sent to the model: {}.",
                file_path, size_str, dim_str, reason
            )),
        }
    } else {
        ToolOutput::new(format!(
            "Image: {} ({})\nDimensions: {}\nImage too large for vision (max 20MB).",
            file_path, size_str, dim_str
        ))
    };

    output = output.with_title(format!("📷 {}", file_path));
    Ok(output)
}

/// Get image dimensions from raw data (duplicated from tui::image for convenience)
fn get_image_dimensions_from_data(data: &[u8]) -> Option<(u32, u32)> {
    // PNG: check signature and parse IHDR chunk
    if data.len() > 24 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return Some((width, height));
    }

    // JPEG: look for SOF0/SOF2 markers
    if data.len() > 2 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = data[i + 1];
            // SOF0 (baseline) or SOF2 (progressive)
            if marker == 0xC0 || marker == 0xC2 {
                let height = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
                let width = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
                return Some((width, height));
            }
            // Skip to next marker
            if i + 3 < data.len() {
                let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
                i += 2 + len;
            } else {
                break;
            }
        }
    }

    // GIF: parse header
    if data.len() > 10 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        let width = u16::from_le_bytes([data[6], data[7]]) as u32;
        let height = u16::from_le_bytes([data[8], data[9]]) as u32;
        return Some((width, height));
    }

    None
}

/// Check if a file is a Jupyter notebook based on extension
fn is_notebook_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ipynb"))
}

/// Check if a file is a PDF based on extension
fn is_pdf_file(path: &Path) -> bool {
    if let Some(ext) = path.extension() {
        ext.to_string_lossy().to_lowercase() == "pdf"
    } else {
        false
    }
}

/// Handle reading a PDF file - extract text content
#[cfg(feature = "pdf")]
fn handle_pdf_file(path: &Path, file_path: &str) -> Result<ToolOutput> {
    // Get file metadata
    let metadata = std::fs::metadata(path)?;
    let file_size = metadata.len();

    let size_str = if file_size < 1024 {
        format!("{} bytes", file_size)
    } else if file_size < 1024 * 1024 {
        format!("{:.1} KB", file_size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", file_size as f64 / 1024.0 / 1024.0)
    };

    // Extract text from PDF
    match rayucode_pdf::extract_text(path) {
        Ok(text) => {
            let mut output = String::new();
            output.push_str(&format!("PDF: {} ({})\n", file_path, size_str));
            output.push_str(&format!("{}\n", "=".repeat(60)));

            // Split into pages (pdf_extract uses form feed \x0c as page separator)
            let pages: Vec<&str> = text.split('\x0c').collect();
            let page_count = pages.len();

            output.push_str(&format!("Pages: {}\n\n", page_count));

            for (i, page) in pages.iter().enumerate() {
                let page_text = page.trim();
                if !page_text.is_empty() {
                    output.push_str(&format!("--- Page {} ---\n", i + 1));
                    // Limit each page to reasonable length
                    if page_text.len() > 10000 {
                        output.push_str(crate::util::truncate_str(page_text, 10000));
                        output.push_str("\n... (page truncated)\n");
                    } else {
                        output.push_str(page_text);
                    }
                    output.push_str("\n\n");
                }
            }

            Ok(ToolOutput::new(output))
        }
        Err(e) => {
            // Fall back to metadata only if text extraction fails
            Ok(ToolOutput::new(format!(
                "PDF: {} ({})\nCould not extract text: {}\nThis may be a scanned/image-based PDF.",
                file_path, size_str, e
            )))
        }
    }
}

/// Handle reading a PDF file when PDF support is not compiled in.
#[cfg(not(feature = "pdf"))]
fn handle_pdf_file(path: &Path, file_path: &str) -> Result<ToolOutput> {
    let metadata = std::fs::metadata(path)?;
    let file_size = metadata.len();

    let size_str = if file_size < 1024 {
        format!("{} bytes", file_size)
    } else if file_size < 1024 * 1024 {
        format!("{:.1} KB", file_size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", file_size as f64 / 1024.0 / 1024.0)
    };

    Ok(ToolOutput::new(format!(
        "PDF: {} ({})\nPDF text extraction is not available in this build. Rebuild with the `pdf` feature enabled to extract text.",
        file_path, size_str
    )))
}
