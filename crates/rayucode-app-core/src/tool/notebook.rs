//! Jupyter notebook (`.ipynb`) parsing, rendering, and cell-level editing.
//!
//! Keeps `.ipynb` manipulation lossless: unknown top-level, cell, and metadata
//! fields survive edits, existing indentation and line endings are preserved,
//! and nbformat v4 cell invariants (`id`, `execution_count`, `outputs`) are
//! maintained across replace, insert, delete, and cell-type conversions.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use similar::{ChangeTag, TextDiff};
use std::collections::HashSet;

/// Maximum per-cell text output characters before replacing with a `jq` hint
/// (matches `rayu-cli`'s `LARGE_OUTPUT_THRESHOLD`).
const LARGE_OUTPUT_THRESHOLD_CHARS: usize = 10_000;

/// Maximum decoded image payload size per attached notebook image output (2 MiB).
const MAX_NOTEBOOK_IMAGE_BYTES: usize = 2 * 1024 * 1024;

/// Upper bound on non-whitespace base64 length for `MAX_NOTEBOOK_IMAGE_BYTES`
/// so oversized plot payloads can be rejected before allocating/decoding.
const MAX_NOTEBOOK_IMAGE_BASE64_LEN: usize = (MAX_NOTEBOOK_IMAGE_BYTES * 4 / 3) + 16;

/// Maximum number of cell output images attached per notebook read so a notebook
/// packed with dozens of plots cannot overwhelm multimodal token budgets.
const MAX_NOTEBOOK_IMAGES_PER_READ: usize = 5;

/// Default `.ipynb` JSON indentation when none can be inferred from the file.
const DEFAULT_IPYNB_INDENT: &str = " ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotebookEditMode {
    Replace,
    Insert,
    Delete,
}

impl NotebookEditMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Insert => "insert",
            Self::Delete => "delete",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "replace" => Ok(Self::Replace),
            "insert" => Ok(Self::Insert),
            "delete" => Ok(Self::Delete),
            _ => {
                bail!("Invalid edit_mode '{raw}': must be one of 'replace', 'insert', or 'delete'.")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotebookCellType {
    Code,
    Markdown,
}

impl NotebookCellType {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "code" => Ok(Self::Code),
            "markdown" => Ok(Self::Markdown),
            _ => bail!("Invalid cell_type '{raw}': must be 'code' or 'markdown'."),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct NotebookEditRequest<'a> {
    pub cell_id: Option<&'a str>,
    pub new_source: Option<&'a str>,
    pub cell_type: Option<NotebookCellType>,
    pub edit_mode: NotebookEditMode,
}

#[derive(Debug, Clone)]
pub(super) struct NotebookEditOutcome {
    pub updated_content: String,
    pub cell_id: String,
    pub cell_index: usize,
    pub cell_type: String,
    pub language: String,
    pub edit_mode: NotebookEditMode,
    pub old_source: String,
    pub new_source: String,
    pub total_cells: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NotebookImageOutput {
    pub media_type: String,
    pub base64_data: String,
    pub label: String,
    /// 0-based inclusive start line in `RenderedNotebook.text` for the owning cell.
    pub line_start: usize,
    /// 0-based exclusive end line in `RenderedNotebook.text` for the owning cell.
    pub line_end: usize,
}

#[derive(Debug, Clone)]
pub(super) struct RenderedNotebook {
    pub text: String,
    pub cell_count: usize,
    pub language: String,
    pub images: Vec<NotebookImageOutput>,
}

/// Parse a positional `cell-N` identifier into a 0-based cell index.
pub(super) fn parse_cell_index(cell_id: &str) -> Option<usize> {
    let digits = cell_id.strip_prefix("cell-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

/// Extract the text source from a Jupyter cell's `"source"` field, which per
/// nbformat may be either a single string or an array of line strings.
pub(super) fn cell_source_text(cell: &Value) -> String {
    match cell.get("source") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(lines)) => {
            let mut out = String::new();
            for line in lines {
                if let Some(part) = line.as_str() {
                    out.push_str(part);
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// Convert a source string into Jupyter's canonical line-array representation.
/// Lossless round-trip: concatenating all array elements reproduces `source`
/// byte-for-byte.
pub(super) fn source_to_nbformat_lines(source: &str) -> Value {
    if source.is_empty() {
        return Value::Array(Vec::new());
    }
    Value::Array(
        source
            .split_inclusive('\n')
            .map(|line| Value::String(line.to_string()))
            .collect(),
    )
}

/// Detect notebook programming language from `metadata.language_info.name`,
/// defaulting to `"python"`.
pub(super) fn notebook_language(notebook: &Value) -> String {
    notebook
        .get("metadata")
        .and_then(|m| m.get("language_info"))
        .and_then(|li| li.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("python")
        .to_string()
}

/// True when the notebook's nbformat version supports per-cell `id` fields
/// (nbformat >= 4.5, per JEP-62).
fn supports_cell_ids(notebook: &Value) -> bool {
    let major = notebook
        .get("nbformat")
        .and_then(Value::as_u64)
        .unwrap_or(4);
    let minor = notebook
        .get("nbformat_minor")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    major > 4 || (major == 4 && minor >= 5)
}

/// Generate a unique JEP-62 cell ID (`^[a-zA-Z0-9-_]{1,64}$`) that does not
/// collide with any existing cell ID in `cells`.
fn generate_unique_cell_id(cells: &[Value]) -> String {
    let existing: HashSet<&str> = cells
        .iter()
        .filter_map(|c| c.get("id").and_then(Value::as_str))
        .collect();
    for _ in 0..32 {
        let candidate: String = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        if !existing.contains(candidate.as_str()) {
            return candidate;
        }
    }
    uuid::Uuid::new_v4().simple().to_string()
}

/// Resolve `cell_id` to a 0-based index into `cells`:
/// 1. Exact match against a cell's `"id"` field.
/// 2. Fallback to `cell-N` 0-based positional index.
fn resolve_cell_index(cells: &[Value], cell_id: &str) -> Result<usize> {
    if let Some(pos) = cells
        .iter()
        .position(|cell| cell.get("id").and_then(Value::as_str) == Some(cell_id))
    {
        return Ok(pos);
    }
    if let Some(index) = parse_cell_index(cell_id) {
        if index < cells.len() {
            return Ok(index);
        }
        if cells.is_empty() {
            bail!("Cell with index {index} does not exist (notebook has 0 cells).");
        }
        bail!(
            "Cell with index {index} does not exist in notebook (notebook has {} cells, valid indices 0..{}).",
            cells.len(),
            cells.len()
        );
    }
    bail!("Cell with ID \"{cell_id}\" not found in notebook.");
}

/// Strip an optional UTF-8 BOM so Windows-saved `.ipynb` files parse cleanly.
fn strip_utf8_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{feff}').unwrap_or(raw)
}

/// POSIX single-quote a file path for shell hints (e.g., `jq` fallback command).
fn shell_single_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

/// Detect the indentation unit used by an existing JSON document (defaulting to
/// 1 space, Jupyter's standard `.ipynb` indent).
fn detect_json_indent(raw: &str) -> String {
    let mut lines = strip_utf8_bom(raw).lines();
    let Some(first) = lines.next() else {
        return DEFAULT_IPYNB_INDENT.to_string();
    };
    if !first.trim_start().starts_with('{') {
        return DEFAULT_IPYNB_INDENT.to_string();
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let ws_len = line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        if ws_len > 0 {
            let ws = &line[..ws_len];
            if ws.starts_with('\t') {
                return "\t".to_string();
            }
            if ws_len <= 8 {
                return ws.to_string();
            }
        }
        break;
    }
    DEFAULT_IPYNB_INDENT.to_string()
}

/// Serialize a notebook JSON value preserving the file's original indentation,
/// line-ending style (CRLF vs LF), and trailing newline.
fn serialize_notebook(notebook: &Value, original_content: &str) -> Result<String> {
    let indent = detect_json_indent(original_content);
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut buf = Vec::with_capacity(original_content.len().max(256));
    let mut serializer = serde_json::Serializer::with_formatter(&mut buf, formatter);
    serde::Serialize::serialize(notebook, &mut serializer)
        .context("Failed to serialize updated notebook JSON")?;
    let mut out = String::from_utf8(buf).context("Serialized notebook JSON was not valid UTF-8")?;

    let uses_crlf = original_content.contains("\r\n");
    let has_trailing_newline = original_content.ends_with('\n');
    if uses_crlf {
        out = out.replace('\n', "\r\n");
    }
    if has_trailing_newline {
        out.push_str(if uses_crlf { "\r\n" } else { "\n" });
    }
    Ok(out)
}

/// Validate that raw text is a valid Jupyter notebook JSON document (object with
/// a `"cells"` array).
pub(super) fn is_valid_notebook_json(raw: &str) -> bool {
    serde_json::from_str::<Value>(strip_utf8_bom(raw))
        .ok()
        .is_some_and(|value| value.is_object() && value.get("cells").is_some_and(Value::is_array))
}

/// Apply a replace, insert, or delete operation to notebook JSON content in
/// memory without touching the filesystem.
pub(super) fn apply_notebook_edit(
    original_content: &str,
    request: NotebookEditRequest<'_>,
) -> Result<NotebookEditOutcome> {
    let mut notebook: Value = serde_json::from_str(strip_utf8_bom(original_content))
        .map_err(|err| anyhow!("Notebook is not valid JSON: {err}"))?;
    if !notebook.is_object() {
        bail!("Notebook JSON root must be an object.");
    }
    let language = notebook_language(&notebook);
    let use_cell_ids = supports_cell_ids(&notebook);

    let cells = notebook
        .get_mut("cells")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("Notebook JSON is missing a valid 'cells' array."))?;

    let cell_id_opt = request.cell_id.map(str::trim).filter(|s| !s.is_empty());

    match request.edit_mode {
        NotebookEditMode::Insert => {
            let cell_type = request.cell_type.ok_or_else(|| {
                anyhow!("cell_type ('code' or 'markdown') is required when edit_mode is 'insert'.")
            })?;
            let new_source = request
                .new_source
                .ok_or_else(|| anyhow!("new_source is required when edit_mode is 'insert'."))?;

            let insert_index = match cell_id_opt {
                None => 0,
                Some(anchor_id) => {
                    if cells.is_empty() {
                        bail!(
                            "Cell \"{anchor_id}\" not found (notebook has 0 cells; omit cell_id to insert at the beginning)."
                        );
                    }
                    resolve_cell_index(cells, anchor_id)? + 1
                }
            };

            let mut cell_map = Map::new();
            cell_map.insert(
                "cell_type".to_string(),
                Value::String(cell_type.as_str().to_string()),
            );
            let reported_cell_id = if use_cell_ids {
                let id = generate_unique_cell_id(cells);
                cell_map.insert("id".to_string(), Value::String(id.clone()));
                id
            } else {
                format!("cell-{insert_index}")
            };
            cell_map.insert("metadata".to_string(), json!({}));
            if cell_type == NotebookCellType::Code {
                cell_map.insert("execution_count".to_string(), Value::Null);
                cell_map.insert("outputs".to_string(), Value::Array(Vec::new()));
            }
            cell_map.insert("source".to_string(), source_to_nbformat_lines(new_source));

            cells.insert(insert_index, Value::Object(cell_map));
            let total_cells = cells.len();
            let updated_content = serialize_notebook(&notebook, original_content)?;
            Ok(NotebookEditOutcome {
                updated_content,
                cell_id: reported_cell_id,
                cell_index: insert_index,
                cell_type: cell_type.as_str().to_string(),
                language,
                edit_mode: NotebookEditMode::Insert,
                old_source: String::new(),
                new_source: new_source.to_string(),
                total_cells,
            })
        }
        NotebookEditMode::Delete => {
            let target_id = cell_id_opt
                .ok_or_else(|| anyhow!("cell_id must be specified when edit_mode is 'delete'."))?;
            let index = resolve_cell_index(cells, target_id)?;
            let removed = cells.remove(index);
            let old_source = cell_source_text(&removed);
            let removed_type = removed
                .get("cell_type")
                .and_then(Value::as_str)
                .unwrap_or("code")
                .to_string();
            let reported_id = removed
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| target_id.to_string());
            let total_cells = cells.len();
            let updated_content = serialize_notebook(&notebook, original_content)?;
            Ok(NotebookEditOutcome {
                updated_content,
                cell_id: reported_id,
                cell_index: index,
                cell_type: removed_type,
                language,
                edit_mode: NotebookEditMode::Delete,
                old_source,
                new_source: String::new(),
                total_cells,
            })
        }
        NotebookEditMode::Replace => {
            let target_id = cell_id_opt
                .ok_or_else(|| anyhow!("cell_id must be specified when edit_mode is 'replace'."))?;
            let new_source = request
                .new_source
                .ok_or_else(|| anyhow!("new_source is required when edit_mode is 'replace'."))?;
            let index = resolve_cell_index(cells, target_id)?;
            let cell = cells
                .get_mut(index)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| anyhow!("Cell at index {index} is not a JSON object."))?;

            let old_source = cell_source_text(&Value::Object(cell.clone()));
            let current_type = cell
                .get("cell_type")
                .and_then(Value::as_str)
                .unwrap_or("code")
                .to_string();
            let effective_type = request
                .cell_type
                .map(|ct| ct.as_str().to_string())
                .unwrap_or(current_type);
            let reported_id = cell
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("cell-{index}"));

            cell.insert(
                "cell_type".to_string(),
                Value::String(effective_type.clone()),
            );
            cell.insert("source".to_string(), source_to_nbformat_lines(new_source));
            cell.entry("metadata".to_string())
                .or_insert_with(|| json!({}));

            if effective_type == "code" {
                // Reset execution state since cell source was replaced.
                cell.insert("execution_count".to_string(), Value::Null);
                cell.insert("outputs".to_string(), Value::Array(Vec::new()));
            } else {
                // Non-code cells (markdown/raw) must not carry code-only keys per nbformat v4.
                cell.remove("execution_count");
                cell.remove("outputs");
            }

            let total_cells = cells.len();
            let updated_content = serialize_notebook(&notebook, original_content)?;
            Ok(NotebookEditOutcome {
                updated_content,
                cell_id: reported_id,
                cell_index: index,
                cell_type: effective_type,
                language,
                edit_mode: NotebookEditMode::Replace,
                old_source,
                new_source: new_source.to_string(),
                total_cells,
            })
        }
    }
}

/// Generate a compact line-numbered cell diff (`42- old` / `42+ new`, max 30 lines)
/// for human/model readability and `FileTouch` previews.
pub(super) fn generate_cell_diff(old: &str, new: &str) -> String {
    const MAX_LINES: usize = 30;
    let diff = TextDiff::from_lines(old, new);
    let mut output = String::new();
    let mut lines_shown = 0usize;
    let mut old_line = 1usize;
    let mut new_line = 1usize;

    for change in diff.iter_all_changes() {
        let (prefix, number) = match change.tag() {
            ChangeTag::Equal => {
                old_line += 1;
                new_line += 1;
                continue;
            }
            ChangeTag::Delete => {
                let n = old_line;
                old_line += 1;
                ("-", n)
            }
            ChangeTag::Insert => {
                let n = new_line;
                new_line += 1;
                ("+", n)
            }
        };
        let trimmed = change.value().trim_end_matches(['\r', '\n']);
        if trimmed.trim().is_empty() {
            continue;
        }
        if lines_shown >= MAX_LINES {
            output.push_str("...\n");
            break;
        }
        output.push_str(&format!("{number}{prefix} {trimmed}\n"));
        lines_shown += 1;
    }

    output.trim_end().to_string()
}

fn join_nbformat_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

enum ImageExtractOutcome {
    None,
    LimitReached,
    TooLarge,
    Image(NotebookImageOutput),
}

fn has_supported_image_payload(data: &Map<String, Value>) -> bool {
    let Some(val) = data.get("image/png").or_else(|| data.get("image/jpeg")) else {
        return false;
    };
    match val {
        Value::String(s) => s.bytes().any(|b| !b.is_ascii_whitespace()),
        Value::Array(parts) => parts
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s.bytes().any(|b| !b.is_ascii_whitespace())),
        _ => false,
    }
}

fn collect_bounded_base64(val: &Value, max_len: usize) -> Option<Result<String, ()>> {
    let mut compact = String::new();
    let mut push_chunk = |chunk: &str| -> Result<(), ()> {
        for ch in chunk.chars() {
            if ch.is_whitespace() {
                continue;
            }
            if compact.len() >= max_len {
                return Err(());
            }
            compact.push(ch);
        }
        Ok(())
    };
    match val {
        Value::String(s) => {
            if push_chunk(s).is_err() {
                return Some(Err(()));
            }
        }
        Value::Array(parts) => {
            for part in parts.iter().filter_map(Value::as_str) {
                if push_chunk(part).is_err() {
                    return Some(Err(()));
                }
            }
        }
        _ => return None,
    }
    if compact.is_empty() {
        None
    } else {
        Some(Ok(compact))
    }
}

fn extract_output_image(
    data: &Map<String, Value>,
    display_path: &str,
    cell_id: &str,
    remaining_budget: usize,
) -> ImageExtractOutcome {
    if !has_supported_image_payload(data) {
        return ImageExtractOutcome::None;
    }
    if remaining_budget == 0 {
        return ImageExtractOutcome::LimitReached;
    }
    let Some(val) = data.get("image/png").or_else(|| data.get("image/jpeg")) else {
        return ImageExtractOutcome::None;
    };
    let compact = match collect_bounded_base64(val, MAX_NOTEBOOK_IMAGE_BASE64_LEN) {
        None => return ImageExtractOutcome::None,
        Some(Err(())) => return ImageExtractOutcome::TooLarge,
        Some(Ok(c)) => c,
    };
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&compact) else {
        return ImageExtractOutcome::None;
    };
    if decoded.len() > MAX_NOTEBOOK_IMAGE_BYTES {
        return ImageExtractOutcome::TooLarge;
    }
    let Ok(normalized) = crate::image_normalize::normalize_image_bytes(decoded) else {
        return ImageExtractOutcome::None;
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(&normalized.data);
    ImageExtractOutcome::Image(NotebookImageOutput {
        media_type: normalized.media_type.to_string(),
        base64_data: encoded,
        label: format!("{display_path}#{cell_id}"),
        line_start: 0,
        line_end: 0,
    })
}

fn extract_output_text(output: &Value) -> Option<String> {
    let output_type = output.get("output_type").and_then(Value::as_str)?;
    match output_type {
        "stream" => Some(join_nbformat_text(output.get("text"))),
        "execute_result" | "display_data" => {
            let data = output.get("data").and_then(Value::as_object);
            Some(
                data.map(|d| join_nbformat_text(d.get("text/plain")))
                    .unwrap_or_default(),
            )
        }
        "error" => {
            let ename = output
                .get("ename")
                .and_then(Value::as_str)
                .unwrap_or("Error");
            let evalue = output.get("evalue").and_then(Value::as_str).unwrap_or("");
            let traceback = output
                .get("traceback")
                .and_then(Value::as_array)
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            Some(if traceback.is_empty() {
                format!("{ename}: {evalue}")
            } else {
                format!("{ename}: {evalue}\n{traceback}")
            })
        }
        _ => None,
    }
}

/// Parse and render a Jupyter notebook `.ipynb` for `ReadTool`, matching
/// `rayu-cli`'s `<cell id="...">` format with cell metadata, formatted outputs,
/// large-output truncation hints, and validated inline images.
pub(super) fn render_notebook_for_read(raw: &str, display_path: &str) -> Result<RenderedNotebook> {
    let notebook: Value = serde_json::from_str(strip_utf8_bom(raw))
        .map_err(|err| anyhow!("Notebook is not valid JSON: {err}"))?;
    let cells = notebook
        .get("cells")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Notebook JSON is missing a valid 'cells' array."))?;
    let language = notebook_language(&notebook);

    if cells.is_empty() {
        return Ok(RenderedNotebook {
            text: format!("(empty notebook: {display_path}, 0 cells)"),
            cell_count: 0,
            language,
            images: Vec::new(),
        });
    }

    let mut sections: Vec<String> = Vec::with_capacity(cells.len());
    let mut images: Vec<NotebookImageOutput> = Vec::new();
    let mut current_line = 0usize;

    for (index, cell) in cells.iter().enumerate() {
        let cell_id = cell
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("cell-{index}"));
        let cell_type = cell
            .get("cell_type")
            .and_then(Value::as_str)
            .unwrap_or("code");
        let source = cell_source_text(cell);

        let mut metadata = String::new();
        if cell_type != "code" {
            metadata.push_str(&format!("<cell_type>{cell_type}</cell_type>"));
        }
        if cell_type == "code" && language != "python" {
            metadata.push_str(&format!("<language>{language}</language>"));
        }

        let mut cell_block =
            format!("<cell id=\"{cell_id}\">{metadata}{source}</cell id=\"{cell_id}\">");
        let mut cell_images: Vec<NotebookImageOutput> = Vec::new();

        if cell_type == "code"
            && let Some(raw_outputs) = cell.get("outputs").and_then(Value::as_array)
            && !raw_outputs.is_empty()
        {
            let text_outputs: Vec<Option<String>> =
                raw_outputs.iter().map(extract_output_text).collect();
            let text_chars: usize = text_outputs
                .iter()
                .flatten()
                .map(|t| t.chars().count())
                .sum();

            if text_chars > LARGE_OUTPUT_THRESHOLD_CHARS {
                let quoted_path = shell_single_quote(display_path);
                cell_block.push_str(&format!(
                    "\nOutputs are too large to include. Use bash with: cat {quoted_path} | jq '.cells[{index}].outputs'"
                ));
            } else {
                for (raw_output, text_opt) in raw_outputs.iter().zip(text_outputs.into_iter()) {
                    if let Some(text) = text_opt {
                        let trimmed = text.trim_end_matches(['\r', '\n']);
                        if !trimmed.is_empty() {
                            cell_block.push('\n');
                            cell_block.push_str(trimmed);
                        }
                    }
                    let output_type = raw_output.get("output_type").and_then(Value::as_str);
                    if matches!(output_type, Some("execute_result" | "display_data"))
                        && let Some(data) = raw_output.get("data").and_then(Value::as_object)
                    {
                        let remaining = MAX_NOTEBOOK_IMAGES_PER_READ
                            .saturating_sub(images.len() + cell_images.len());
                        match extract_output_image(data, display_path, &cell_id, remaining) {
                            ImageExtractOutcome::None => {}
                            ImageExtractOutcome::Image(img) => cell_images.push(img),
                            ImageExtractOutcome::LimitReached => {
                                cell_block.push_str(
                                    "\n[image output omitted: per-read image limit reached]",
                                );
                            }
                            ImageExtractOutcome::TooLarge => {
                                cell_block
                                    .push_str("\n[image output omitted: exceeds 2 MiB limit]");
                            }
                        }
                    }
                }
            }
        }

        let cell_line_count = cell_block.split('\n').count();
        let cell_line_start = current_line;
        let cell_line_end = current_line + cell_line_count;
        for mut img in cell_images {
            img.line_start = cell_line_start;
            img.line_end = cell_line_end;
            images.push(img);
        }
        current_line = cell_line_end;
        sections.push(cell_block);
    }

    Ok(RenderedNotebook {
        text: sections.join("\n"),
        cell_count: cells.len(),
        language,
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_nb_45() -> String {
        r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro-1",
   "metadata": {},
   "source": [
    "# Analysis\n",
    "Initial notes"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": 3,
   "id": "calc-2",
   "metadata": {
    "tags": [
     "parameters"
    ]
   },
   "outputs": [
    {
     "name": "stdout",
     "output_type": "stream",
     "text": [
      "42\n"
     ]
    }
   ],
   "source": [
    "x = 21\n",
    "print(x * 2)"
   ]
  }
 ],
 "metadata": {
  "kernelspec": {
   "display_name": "Python 3",
   "language": "python",
   "name": "python3"
  },
  "language_info": {
   "name": "python"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##
        .to_string()
    }

    fn sample_nb_44_no_ids() -> String {
        r#"{
  "cells": [
    {
      "cell_type": "code",
      "execution_count": 1,
      "metadata": {},
      "outputs": [],
      "source": "a = 1"
    }
  ],
  "metadata": {
    "language_info": {
      "name": "julia"
    }
  },
  "nbformat": 4,
  "nbformat_minor": 4
}"#
        .to_string()
    }

    #[test]
    fn parse_cell_index_handles_valid_and_invalid_ids() {
        assert_eq!(parse_cell_index("cell-0"), Some(0));
        assert_eq!(parse_cell_index("cell-12"), Some(12));
        assert_eq!(parse_cell_index("cell-"), None);
        assert_eq!(parse_cell_index("cell--1"), None);
        assert_eq!(parse_cell_index("cell-abc"), None);
        assert_eq!(parse_cell_index("intro-1"), None);
        assert_eq!(parse_cell_index("0"), None);
    }

    #[test]
    fn source_to_nbformat_lines_round_trips_losslessly() {
        for sample in ["", "single", "single\n", "a\nb", "a\nb\n", "a\r\nb\r\n"] {
            let lines = source_to_nbformat_lines(sample);
            let cell = json!({ "source": lines });
            assert_eq!(
                cell_source_text(&cell),
                sample,
                "round-trip failed for {sample:?}"
            );
        }
    }

    #[test]
    fn replace_code_cell_by_id_clears_outputs_and_preserves_metadata_and_indent() {
        let original = sample_nb_45();
        let outcome = apply_notebook_edit(
            &original,
            NotebookEditRequest {
                cell_id: Some("calc-2"),
                new_source: Some("x = 100\nprint(x)"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .expect("replace should succeed");

        assert_eq!(outcome.cell_id, "calc-2");
        assert_eq!(outcome.cell_index, 1);
        assert_eq!(outcome.cell_type, "code");
        assert_eq!(outcome.language, "python");
        assert_eq!(outcome.old_source, "x = 21\nprint(x * 2)");
        assert_eq!(outcome.new_source, "x = 100\nprint(x)");
        assert_eq!(outcome.total_cells, 2);

        let parsed: Value = serde_json::from_str(&outcome.updated_content).unwrap();
        let cell = &parsed["cells"][1];
        assert_eq!(cell["cell_type"], "code");
        assert_eq!(cell["execution_count"], Value::Null);
        assert_eq!(cell["outputs"], json!([]));
        assert_eq!(cell["metadata"]["tags"], json!(["parameters"]));
        assert_eq!(cell["source"], json!(["x = 100\n", "print(x)"]));
        // Preserves 1-space indent and trailing newline.
        assert!(outcome.updated_content.starts_with("{\n \"cells\": ["));
        assert!(outcome.updated_content.ends_with('\n'));
    }

    #[test]
    fn replace_converts_code_to_markdown_and_back_with_valid_nbformat_fields() {
        let original = sample_nb_45();
        // code -> markdown removes execution_count and outputs
        let to_md = apply_notebook_edit(
            &original,
            NotebookEditRequest {
                cell_id: Some("calc-2"),
                new_source: Some("## Notes"),
                cell_type: Some(NotebookCellType::Markdown),
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .expect("code -> markdown");
        let parsed: Value = serde_json::from_str(&to_md.updated_content).unwrap();
        let cell = parsed["cells"][1].as_object().unwrap();
        assert_eq!(
            cell.get("cell_type").and_then(Value::as_str),
            Some("markdown")
        );
        assert!(!cell.contains_key("execution_count"));
        assert!(!cell.contains_key("outputs"));

        // markdown -> code initializes execution_count=null and outputs=[]
        let to_code = apply_notebook_edit(
            &to_md.updated_content,
            NotebookEditRequest {
                cell_id: Some("calc-2"),
                new_source: Some("y = 7"),
                cell_type: Some(NotebookCellType::Code),
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .expect("markdown -> code");
        let parsed: Value = serde_json::from_str(&to_code.updated_content).unwrap();
        let cell = parsed["cells"][1].as_object().unwrap();
        assert_eq!(cell.get("cell_type").and_then(Value::as_str), Some("code"));
        assert_eq!(cell.get("execution_count"), Some(&Value::Null));
        assert_eq!(cell.get("outputs"), Some(&json!([])));
    }

    #[test]
    fn insert_at_beginning_and_after_cell_id_for_nbformat_45() {
        let original = sample_nb_45();
        // Insert at start (no cell_id)
        let first = apply_notebook_edit(
            &original,
            NotebookEditRequest {
                cell_id: None,
                new_source: Some("# Header"),
                cell_type: Some(NotebookCellType::Markdown),
                edit_mode: NotebookEditMode::Insert,
            },
        )
        .expect("insert at start");
        assert_eq!(first.cell_index, 0);
        assert_eq!(first.total_cells, 3);
        assert!(!first.cell_id.is_empty());
        assert_ne!(first.cell_id, "intro-1");
        assert_ne!(first.cell_id, "calc-2");

        // Insert after intro-1 (now at index 1 -> inserts at index 2)
        let after = apply_notebook_edit(
            &first.updated_content,
            NotebookEditRequest {
                cell_id: Some("intro-1"),
                new_source: Some("import math"),
                cell_type: Some(NotebookCellType::Code),
                edit_mode: NotebookEditMode::Insert,
            },
        )
        .expect("insert after intro-1");
        assert_eq!(after.cell_index, 2);
        assert_eq!(after.total_cells, 4);
        let parsed: Value = serde_json::from_str(&after.updated_content).unwrap();
        let inserted = &parsed["cells"][2];
        assert_eq!(inserted["cell_type"], "code");
        assert_eq!(inserted["id"], after.cell_id);
        assert_eq!(inserted["execution_count"], Value::Null);
        assert_eq!(inserted["outputs"], json!([]));
        assert_eq!(cell_source_text(inserted), "import math");
    }

    #[test]
    fn nbformat_44_uses_positional_cell_n_and_omits_id_key_on_insert() {
        let original = sample_nb_44_no_ids();
        let inserted = apply_notebook_edit(
            &original,
            NotebookEditRequest {
                cell_id: Some("cell-0"),
                new_source: Some("b = 2"),
                cell_type: Some(NotebookCellType::Code),
                edit_mode: NotebookEditMode::Insert,
            },
        )
        .expect("insert in nbformat 4.4");

        assert_eq!(inserted.cell_index, 1);
        assert_eq!(inserted.cell_id, "cell-1");
        assert_eq!(inserted.language, "julia");
        let parsed: Value = serde_json::from_str(&inserted.updated_content).unwrap();
        assert!(parsed["cells"][1].get("id").is_none());
        // Preserves 2-space indent and absence of trailing newline.
        assert!(inserted.updated_content.starts_with("{\n  \"cells\": ["));
        assert!(!inserted.updated_content.ends_with('\n'));
    }

    #[test]
    fn delete_cell_by_id_and_by_positional_index() {
        let original = sample_nb_45();
        let deleted = apply_notebook_edit(
            &original,
            NotebookEditRequest {
                cell_id: Some("intro-1"),
                new_source: None,
                cell_type: None,
                edit_mode: NotebookEditMode::Delete,
            },
        )
        .expect("delete should succeed without new_source");
        assert_eq!(deleted.cell_id, "intro-1");
        assert_eq!(deleted.cell_type, "markdown");
        assert_eq!(deleted.old_source, "# Analysis\nInitial notes");
        assert_eq!(deleted.total_cells, 1);

        let deleted_second = apply_notebook_edit(
            &deleted.updated_content,
            NotebookEditRequest {
                cell_id: Some("cell-0"),
                new_source: Some(""),
                cell_type: None,
                edit_mode: NotebookEditMode::Delete,
            },
        )
        .expect("delete by cell-0");
        assert_eq!(deleted_second.cell_id, "calc-2");
        assert_eq!(deleted_second.total_cells, 0);
    }

    #[test]
    fn exact_cell_id_takes_precedence_over_positional_cell_n() {
        let nb = json!({
            "cells": [
                {"cell_type": "code", "id": "cell-1", "metadata": {}, "execution_count": null, "outputs": [], "source": ["first"]},
                {"cell_type": "code", "id": "other", "metadata": {}, "execution_count": null, "outputs": [], "source": ["second"]}
            ],
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 5
        });
        let raw = serde_json::to_string_pretty(&nb).unwrap();
        let outcome = apply_notebook_edit(
            &raw,
            NotebookEditRequest {
                cell_id: Some("cell-1"),
                new_source: Some("updated first"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .expect("exact match should win");
        assert_eq!(outcome.cell_index, 0);
        let parsed: Value = serde_json::from_str(&outcome.updated_content).unwrap();
        assert_eq!(cell_source_text(&parsed["cells"][0]), "updated first");
        assert_eq!(cell_source_text(&parsed["cells"][1]), "second");
    }

    #[test]
    fn preserves_crlf_line_endings() {
        let original = sample_nb_45().replace('\n', "\r\n");
        let outcome = apply_notebook_edit(
            &original,
            NotebookEditRequest {
                cell_id: Some("intro-1"),
                new_source: Some("# Updated"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .unwrap();
        assert!(outcome.updated_content.contains("\r\n"));
        assert!(!outcome.updated_content.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn validation_rejects_invalid_inputs_cleanly() {
        let nb = sample_nb_45();
        // Insert without cell_type
        let err = apply_notebook_edit(
            &nb,
            NotebookEditRequest {
                cell_id: None,
                new_source: Some("x = 1"),
                cell_type: None,
                edit_mode: NotebookEditMode::Insert,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("cell_type"), "{err}");

        // Replace without cell_id
        let err = apply_notebook_edit(
            &nb,
            NotebookEditRequest {
                cell_id: None,
                new_source: Some("x = 1"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("cell_id"), "{err}");

        // Out-of-bounds cell-N
        let err = apply_notebook_edit(
            &nb,
            NotebookEditRequest {
                cell_id: Some("cell-9"),
                new_source: Some("x = 1"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("index 9"), "{err}");

        // Unknown cell ID
        let err = apply_notebook_edit(
            &nb,
            NotebookEditRequest {
                cell_id: Some("does-not-exist"),
                new_source: Some("x = 1"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("does-not-exist"), "{err}");

        // Invalid JSON
        assert!(
            apply_notebook_edit(
                "{not json",
                NotebookEditRequest {
                    cell_id: Some("cell-0"),
                    new_source: Some("x"),
                    cell_type: None,
                    edit_mode: NotebookEditMode::Replace,
                }
            )
            .unwrap_err()
            .to_string()
            .contains("not valid JSON")
        );

        // Missing cells array
        assert!(
            apply_notebook_edit(
                "{}",
                NotebookEditRequest {
                    cell_id: Some("cell-0"),
                    new_source: Some("x"),
                    cell_type: None,
                    edit_mode: NotebookEditMode::Replace,
                }
            )
            .unwrap_err()
            .to_string()
            .contains("cells")
        );
    }

    #[test]
    fn render_notebook_for_read_formats_cells_outputs_errors_and_images() {
        // Minimal 1x1 transparent PNG
        const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
        let nb = json!({
            "cells": [
                {
                    "cell_type": "markdown",
                    "id": "md-0",
                    "metadata": {},
                    "source": ["# Title"]
                },
                {
                    "cell_type": "code",
                    "id": "py-1",
                    "execution_count": 1,
                    "metadata": {},
                    "source": ["print('hi')"],
                    "outputs": [
                        {"output_type": "stream", "name": "stdout", "text": ["hi\n"]},
                        {
                            "output_type": "display_data",
                            "data": {
                                "text/plain": ["<Figure>"],
                                "image/png": TINY_PNG_B64
                            },
                            "metadata": {}
                        },
                        {
                            "output_type": "error",
                            "ename": "ValueError",
                            "evalue": "bad",
                            "traceback": ["Traceback...", "ValueError: bad"]
                        }
                    ]
                }
            ],
            "metadata": {"language_info": {"name": "r"}},
            "nbformat": 4,
            "nbformat_minor": 5
        });
        let raw = serde_json::to_string(&nb).unwrap();
        let rendered = render_notebook_for_read(&raw, "demo.ipynb").unwrap();

        assert_eq!(rendered.cell_count, 2);
        assert_eq!(rendered.language, "r");
        assert!(rendered.text.contains(
            "<cell id=\"md-0\"><cell_type>markdown</cell_type># Title</cell id=\"md-0\">"
        ));
        assert!(
            rendered
                .text
                .contains("<cell id=\"py-1\"><language>r</language>print('hi')</cell id=\"py-1\">")
        );
        assert!(rendered.text.contains("hi\n"));
        assert!(rendered.text.contains("<Figure>"));
        assert!(rendered.text.contains("ValueError: bad"));
        assert_eq!(rendered.images.len(), 1);
        assert_eq!(rendered.images[0].media_type, "image/png");
        assert_eq!(rendered.images[0].label, "demo.ipynb#py-1");
    }

    #[test]
    fn render_notebook_for_read_replaces_oversized_cell_output_with_jq_hint() {
        let huge = "a".repeat(LARGE_OUTPUT_THRESHOLD_CHARS + 500);
        let nb = json!({
            "cells": [
                {
                    "cell_type": "code",
                    "execution_count": 1,
                    "metadata": {},
                    "source": ["big()"],
                    "outputs": [
                        {"output_type": "stream", "name": "stdout", "text": huge}
                    ]
                }
            ],
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 4
        });
        let rendered =
            render_notebook_for_read(&serde_json::to_string(&nb).unwrap(), "big.ipynb").unwrap();
        assert!(
            rendered
                .text
                .contains("<cell id=\"cell-0\">big()</cell id=\"cell-0\">")
        );
        assert!(rendered.text.contains("Outputs are too large to include"));
        assert!(
            rendered
                .text
                .contains("cat 'big.ipynb' | jq '.cells[0].outputs'")
        );
    }

    #[test]
    fn handles_utf8_bom_empty_cell_ids_and_empty_notebook_insert_hint() {
        let with_bom = format!("\u{feff}{}", sample_nb_45());
        assert!(is_valid_notebook_json(&with_bom));
        let rendered = render_notebook_for_read(&with_bom, "bom.ipynb").unwrap();
        assert_eq!(rendered.cell_count, 2);

        let edited = apply_notebook_edit(
            &with_bom,
            NotebookEditRequest {
                cell_id: Some("calc-2"),
                new_source: Some("x = 7"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .unwrap();
        assert!(edited.updated_content.starts_with("{\n \"cells\""));

        // Cell with empty string id should fall back to positional id instead of reporting "".
        let empty_id_nb = json!({
            "cells": [{"cell_type": "code", "id": "", "metadata": {}, "execution_count": null, "outputs": [], "source": ["a = 1"]}],
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 5
        });
        let replaced = apply_notebook_edit(
            &serde_json::to_string(&empty_id_nb).unwrap(),
            NotebookEditRequest {
                cell_id: Some("cell-0"),
                new_source: Some("a = 2"),
                cell_type: None,
                edit_mode: NotebookEditMode::Replace,
            },
        )
        .unwrap();
        assert_eq!(replaced.cell_id, "cell-0");

        // Empty notebook insert with cell_id should hint to omit cell_id.
        let empty_nb = r#"{"cells": [], "metadata": {}, "nbformat": 4, "nbformat_minor": 5}"#;
        let err = apply_notebook_edit(
            empty_nb,
            NotebookEditRequest {
                cell_id: Some("cell-0"),
                new_source: Some("x = 1"),
                cell_type: Some(NotebookCellType::Code),
                edit_mode: NotebookEditMode::Insert,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("omit cell_id"), "{err}");
    }

    #[test]
    fn render_notebook_caps_images_without_decoding_extras_and_flags_oversized_images() {
        const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
        let huge_b64 = "A".repeat(MAX_NOTEBOOK_IMAGE_BASE64_LEN + 64);

        let mut cells: Vec<Value> = (0..6)
            .map(|i| {
                json!({
                    "cell_type": "code",
                    "id": format!("plot-{i}"),
                    "execution_count": i + 1,
                    "metadata": {},
                    "source": [format!("plot({i})")],
                    "outputs": [{
                        "output_type": "display_data",
                        "data": { "image/png": TINY_PNG_B64 },
                        "metadata": {}
                    }]
                })
            })
            .collect();
        // Put an oversized image BEFORE the 5-image cap is reached? Test oversized separately.
        let nb = json!({
            "cells": cells.clone(),
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 5
        });
        let rendered =
            render_notebook_for_read(&serde_json::to_string(&nb).unwrap(), "plots.ipynb").unwrap();
        assert_eq!(rendered.images.len(), MAX_NOTEBOOK_IMAGES_PER_READ);
        assert!(rendered.text.contains("per-read image limit reached"));

        // Oversized single image should be omitted with an explicit notice before decoding.
        cells.truncate(1);
        cells[0]["outputs"][0]["data"]["image/png"] = Value::String(huge_b64);
        let huge_nb = json!({
            "cells": cells,
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": 5
        });
        let rendered_huge =
            render_notebook_for_read(&serde_json::to_string(&huge_nb).unwrap(), "huge.ipynb")
                .unwrap();
        assert!(rendered_huge.images.is_empty());
        assert!(rendered_huge.text.contains("exceeds 2 MiB limit"));
    }

    #[test]
    fn parse_mode_and_cell_type_are_case_insensitive_and_shell_quotes_jq_path() {
        assert_eq!(
            NotebookEditMode::parse(" INSERT ").unwrap(),
            NotebookEditMode::Insert
        );
        assert_eq!(
            NotebookCellType::parse("Markdown").unwrap(),
            NotebookCellType::Markdown
        );
        assert_eq!(
            shell_single_quote("my dir/o'neil $1.ipynb"),
            "'my dir/o'\\''neil $1.ipynb'"
        );
    }
}
