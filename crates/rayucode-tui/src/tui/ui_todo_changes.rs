//! Render a compact "what changed" delta below a `todo` tool call in the chat
//! transcript.
//!
//! The transcript renderer is stateless per message, so the previous todo list
//! is recovered from the most recent earlier `todo` tool message rather than
//! threaded through tool metadata. This keeps the feature reload-safe and does
//! not touch the model-facing tool output (no token cost).
//!
//! The display automatically chooses between two forms based on how much
//! changed:
//! - **Form A (one line):** trivial changes (a single status flip, a lone
//!   content edit) collapse to one summary line.
//! - **Form B (delta block):** substantive changes (items added/removed, the
//!   first plan, or more than one status change) show a header plus one line
//!   per changed item.

use super::messages::todo_complete_blocker_detail;
use super::*;
use crate::message::ToolCall;
use crate::todo::TodoItem;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Maximum number of per-item change lines shown in the delta block before
/// collapsing the remainder into a "+N more" footer.
const MAX_CHANGE_LINES: usize = 6;

/// Convert a public (`name`/`description`/`lane_dependencies`) or legacy
/// (`id`/`content`/`details`/`lane_after`) JSON object into a display `TodoItem`.
pub(super) fn parse_display_todo_item(value: serde_json::Value) -> Option<TodoItem> {
    let mut obj = match value {
        serde_json::Value::Object(obj) => obj,
        _ => return None,
    };
    if let Some(name) = obj.remove("name") {
        let trimmed = name.as_str()?.trim();
        if trimmed.is_empty() {
            return None;
        }
        obj.entry("content".to_string())
            .or_insert_with(|| serde_json::Value::String(trimmed.to_string()));
        obj.entry("id".to_string())
            .or_insert_with(|| serde_json::Value::String(trimmed.to_string()));
    }
    if let Some(description) = obj.remove("description") {
        obj.entry("details".to_string()).or_insert(description);
    }
    if let Some(dependencies) = obj.remove("lane_dependencies") {
        obj.entry("lane_after".to_string()).or_insert(dependencies);
    }
    if obj.get("priority").is_none() {
        obj.insert(
            "priority".to_string(),
            serde_json::Value::String("medium".to_string()),
        );
    }
    serde_json::from_value::<TodoItem>(serde_json::Value::Object(obj)).ok()
}

fn parse_phase_number(value: &serde_json::Value) -> Option<u32> {
    match value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0),
        serde_json::Value::String(raw) => {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                trimmed.parse::<u32>().ok().filter(|v| *v > 0)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_lane_dependencies(lane: &serde_json::Map<String, serde_json::Value>) -> Option<Vec<String>> {
    let value = lane.get("dependencies").or_else(|| lane.get("after"))?;
    let arr = value.as_array()?;
    let deps: Option<Vec<String>> = arr
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect();
    deps
}

fn parse_lane_items(
    lane_obj: &serde_json::Map<String, serde_json::Value>,
    phase_num: u32,
    out: &mut Vec<TodoItem>,
) -> Option<()> {
    let name = lane_obj.get("lane")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let items = lane_obj.get("items")?.as_array()?;
    if items.is_empty() {
        return None;
    }
    let deps = parse_lane_dependencies(lane_obj);
    for raw_item in items {
        let mut item = parse_display_todo_item(raw_item.clone())?;
        item.stage = Some(phase_num);
        item.group = Some(name.to_string());
        if deps.is_some() {
            item.lane_after = deps.clone();
        }
        out.push(item);
    }
    Some(())
}

fn parse_json_array_or_string(value: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    match value {
        serde_json::Value::Array(items) => Some(items.clone()),
        serde_json::Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match serde_json::from_str::<serde_json::Value>(trimmed).ok()? {
                serde_json::Value::Array(items) => Some(items),
                serde_json::Value::Object(obj) => Some(vec![serde_json::Value::Object(obj)]),
                _ => None,
            }
        }
        serde_json::Value::Object(obj) => Some(vec![serde_json::Value::Object(obj.clone())]),
        _ => None,
    }
}

/// Parse a full todo list written by `phases` (canonical or normalized shorthand)
/// or legacy `todos`. Returns `None` for read calls, incremental patches, or
/// malformed payloads.
pub(super) fn todos_from_tool_input(tc: &ToolCall) -> Option<Vec<TodoItem>> {
    if let Some(raw_phases) = tc.input.get("phases").filter(|value| !value.is_null()) {
        let phases_vec = match raw_phases {
            serde_json::Value::Array(arr) => arr.clone(),
            serde_json::Value::String(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed == "null" {
                    return None;
                }
                match serde_json::from_str::<serde_json::Value>(trimmed).ok()? {
                    serde_json::Value::Array(arr) => arr,
                    _ => return None,
                }
            }
            _ => return None,
        };
        const SHORTHAND_KEYS: &[&str] =
            &["phase", "lane", "items", "dependencies", "after", "owner"];
        let mut todos = Vec::new();
        let mut next_phase = 1u32;
        for entry in phases_vec {
            let entry = match entry {
                serde_json::Value::String(raw) => {
                    serde_json::from_str::<serde_json::Value>(raw.trim()).ok()?
                }
                other => other,
            };
            let phase_obj = entry.as_object()?;
            if let Some(lanes_val) = phase_obj.get("lanes") {
                let phase_num = match phase_obj.get("phase") {
                    Some(v) => {
                        let n = parse_phase_number(v)?;
                        next_phase = next_phase.max(n.saturating_add(1));
                        n
                    }
                    None if phase_obj.len() == 1 => {
                        let n = next_phase;
                        next_phase = next_phase.saturating_add(1);
                        n
                    }
                    None => return None,
                };
                let lanes = lanes_val.as_array()?;
                if lanes.is_empty() {
                    return None;
                }
                for lane in lanes {
                    let lane = match lane {
                        serde_json::Value::String(raw) => {
                            serde_json::from_str::<serde_json::Value>(raw.trim()).ok()?
                        }
                        other => other.clone(),
                    };
                    let lane_obj = lane.as_object()?;
                    parse_lane_items(lane_obj, phase_num, &mut todos)?;
                }
            } else if phase_obj.contains_key("lane")
                && phase_obj.contains_key("items")
                && phase_obj
                    .keys()
                    .all(|key| SHORTHAND_KEYS.contains(&key.as_str()))
            {
                let phase_num = match phase_obj.get("phase") {
                    Some(v) => {
                        let n = parse_phase_number(v)?;
                        next_phase = next_phase.max(n.saturating_add(1));
                        n
                    }
                    None => {
                        let n = next_phase;
                        next_phase = next_phase.saturating_add(1);
                        n
                    }
                };
                parse_lane_items(phase_obj, phase_num, &mut todos)?;
            } else {
                return None;
            }
        }
        return Some(todos);
    }
    let todos = tc.input.get("todos").filter(|value| !value.is_null())?;
    let items = match todos {
        serde_json::Value::Array(arr) => arr.clone(),
        serde_json::Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed == "null" {
                return None;
            }
            match serde_json::from_str::<serde_json::Value>(trimmed).ok()? {
                serde_json::Value::Array(arr) => arr,
                _ => return None,
            }
        }
        _ => return None,
    };
    items
        .into_iter()
        .map(parse_display_todo_item)
        .collect::<Option<Vec<_>>>()
}

fn find_item_index(todos: &[TodoItem], key: &str) -> Option<usize> {
    todos
        .iter()
        .position(|t| t.id == key || t.content == key)
}

/// Apply incremental `update`/`add`/`remove` patch edits from a `todo` tool call
/// onto the previous todo list for inline transcript diff rendering.
pub(super) fn apply_display_patch(prev: Option<&[TodoItem]>, tc: &ToolCall) -> Option<Vec<TodoItem>> {
    let has_patch = ["update", "add", "remove"]
        .iter()
        .any(|key| tc.input.get(*key).is_some_and(|v| !v.is_null() && v.as_str() != Some("null")));
    if !has_patch {
        return None;
    }
    let mut todos = prev.unwrap_or(&[]).to_vec();

    if let Some(updates) = tc
        .input
        .get("update")
        .filter(|v| !v.is_null() && v.as_str() != Some("null"))
        .and_then(parse_json_array_or_string)
    {
        for entry in updates {
            let Some(fields) = entry.as_object() else {
                continue;
            };
            let Some(key) = fields
                .get("id")
                .or_else(|| fields.get("name"))
                .and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            let Some(idx) = find_item_index(&todos, key) else {
                continue;
            };
            let target = &mut todos[idx];
            if let Some(status) = fields.get("status").and_then(serde_json::Value::as_str) {
                target.status = status.to_string();
            }
            if let Some(content) = fields
                .get("rename_to")
                .or_else(|| fields.get("content"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                target.content = content.to_string();
            }
            if let Some(details) = fields
                .get("description")
                .or_else(|| fields.get("details"))
                .and_then(serde_json::Value::as_str)
            {
                target.details = Some(details.to_string());
            }
            if let Some(priority) = fields.get("priority").and_then(serde_json::Value::as_str) {
                target.priority = priority.to_string();
            }
            if let Some(stage) = fields
                .get("phase")
                .or_else(|| fields.get("stage"))
                .and_then(parse_phase_number)
            {
                target.stage = Some(stage);
            }
            if let Some(group) = fields
                .get("lane")
                .or_else(|| fields.get("group"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                target.group = Some(group.to_string());
            }
            if let Some(blocker) = fields.get("completely_blocked") {
                if blocker.is_null() {
                    target.completely_blocked = None;
                } else if let Ok(parsed) = serde_json::from_value(blocker.clone()) {
                    target.completely_blocked = Some(parsed);
                }
            }
            if let Some(blocker) = fields.get("external_blocker") {
                if blocker.is_null() {
                    target.external_blocker = None;
                } else if let Ok(parsed) = serde_json::from_value(blocker.clone()) {
                    target.external_blocker = Some(parsed);
                }
            }
        }
    }

    if let Some(adds) = tc
        .input
        .get("add")
        .filter(|v| !v.is_null() && v.as_str() != Some("null"))
        .and_then(parse_json_array_or_string)
    {
        for entry in adds {
            let after = entry
                .get("after")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let Some(mut item) = parse_display_todo_item(entry) else {
                continue;
            };
            if let Some(anchor_key) = after
                && let Some(anchor_idx) = find_item_index(&todos, &anchor_key)
            {
                if item.stage.is_none() {
                    item.stage = todos[anchor_idx].stage;
                }
                if item.group.is_none() {
                    item.group = todos[anchor_idx].group.clone();
                }
                todos.insert(anchor_idx + 1, item);
            } else {
                todos.push(item);
            }
        }
    }

    if let Some(removes) = tc
        .input
        .get("remove")
        .filter(|v| !v.is_null() && v.as_str() != Some("null"))
        .and_then(parse_json_array_or_string)
    {
        let keys: Vec<String> = removes
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        todos.retain(|t| !keys.iter().any(|k| t.id == *k || t.content == *k));
    }

    Some(todos)
}

/// Reconstruct the todo list right before `current_abs_idx` by starting from
/// the most recent full replacement (`phases` / `todos`) and replaying any
/// subsequent successful incremental `update`/`add`/`remove` calls.
pub(super) fn previous_todos(
    messages: &[DisplayMessage],
    current_abs_idx: usize,
) -> Option<Vec<TodoItem>> {
    let end = current_abs_idx.min(messages.len());
    let todo_calls: Vec<&ToolCall> = messages[..end]
        .iter()
        .filter(|msg| msg.effective_role() == "tool")
        .filter(|msg| !tools_ui::tool_output_looks_failed(&msg.content))
        .filter_map(|msg| msg.tool_data.as_ref())
        .filter(|tc| tools_ui::canonical_tool_name(&tc.name) == "todo")
        .collect();

    let mut current: Option<Vec<TodoItem>> = None;
    for tc in todo_calls {
        if let Some(full) = todos_from_tool_input(tc) {
            current = Some(full);
        } else if let Some(patched) = apply_display_patch(current.as_deref(), tc) {
            current = Some(patched);
        }
    }
    current
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TodoChangeKind {
    CompletelyBlocked,
    Added,
    Removed,
    StatusChanged { to: String, blocked: bool },
    ContentEdited { status: String, blocked: bool },
}

#[derive(Debug, Clone)]
struct TodoChange {
    kind: TodoChangeKind,
    content: String,
}

#[derive(Debug, Default)]
struct TodoDiff {
    changes: Vec<TodoChange>,
    is_first: bool,
    added: usize,
    removed: usize,
    status_changes: usize,
    to_completed: usize,
    to_in_progress: usize,
    to_cancelled: usize,
    reopened: usize,
    edited: usize,
    completed: usize,
    total: usize,
}

impl TodoDiff {
    /// Form B (multi-line block) vs Form A (one line). Substantive changes get
    /// the block; minor tweaks collapse to a single summary line.
    fn is_substantive(&self) -> bool {
        self.is_first || self.added > 0 || self.removed > 0 || self.status_changes > 1
    }
}

fn blocked_of(todo: &TodoItem) -> bool {
    crate::todo::is_incomplete_todo(todo)
        && (!todo.blocked_by.is_empty() || crate::todo::todo_has_external_blocker(todo))
}

fn compute_diff(prev: Option<&[TodoItem]>, next: &[TodoItem]) -> TodoDiff {
    let mut diff = TodoDiff {
        is_first: prev.is_none(),
        total: next.len(),
        completed: next.iter().filter(|t| t.status == "completed").count(),
        ..Default::default()
    };

    let prev_items = prev.unwrap_or(&[]);
    let find_prev = |id: &str| prev_items.iter().find(|p| p.id == id);

    for item in next {
        let previous = find_prev(&item.id);
        let blocker_changed = previous
            .map(|old| {
                old.completely_blocked
                    .as_ref()
                    .map(|blocker| &blocker.reason)
                    != item
                        .completely_blocked
                        .as_ref()
                        .map(|blocker| &blocker.reason)
            })
            .unwrap_or(true);
        if crate::todo::todo_completely_blocked(item)
            && (blocker_changed
                || previous
                    .is_some_and(|old| old.status != item.status || old.content != item.content))
        {
            if previous.is_none() {
                diff.added += 1;
            } else {
                diff.edited += 1;
            }
            diff.changes.push(TodoChange {
                kind: TodoChangeKind::CompletelyBlocked,
                content: format!("{} · {}", todo_complete_blocker_detail(item), item.content),
            });
            continue;
        }
        match find_prev(&item.id) {
            None => {
                diff.added += 1;
                diff.changes.push(TodoChange {
                    kind: TodoChangeKind::Added,
                    content: item.content.clone(),
                });
            }
            Some(prev_item) => {
                if prev_item.status != item.status || blocker_changed {
                    diff.status_changes += 1;
                    match item.status.as_str() {
                        "completed" => diff.to_completed += 1,
                        "in_progress" => diff.to_in_progress += 1,
                        "cancelled" => diff.to_cancelled += 1,
                        _ => diff.reopened += 1,
                    }
                    diff.changes.push(TodoChange {
                        kind: TodoChangeKind::StatusChanged {
                            to: item.status.clone(),
                            blocked: blocked_of(item),
                        },
                        content: item.content.clone(),
                    });
                } else if prev_item.content != item.content {
                    diff.edited += 1;
                    diff.changes.push(TodoChange {
                        kind: TodoChangeKind::ContentEdited {
                            status: item.status.clone(),
                            blocked: blocked_of(item),
                        },
                        content: item.content.clone(),
                    });
                }
            }
        }
    }

    for prev_item in prev_items {
        if !next.iter().any(|n| n.id == prev_item.id) {
            diff.removed += 1;
            diff.changes.push(TodoChange {
                kind: TodoChangeKind::Removed,
                content: prev_item.content.clone(),
            });
        }
    }

    diff
}

fn status_icon(status: &str, blocked: bool) -> (&'static str, Color) {
    if blocked && !matches!(status, "completed" | "cancelled") {
        return ("⊘", rgb(180, 140, 100));
    }
    match status {
        "completed" => ("✓", rgb(100, 180, 100)),
        "in_progress" => ("▶", rgb(255, 200, 100)),
        "cancelled" => ("✗", rgb(150, 90, 90)),
        _ => ("○", rgb(120, 120, 130)),
    }
}

/// Leading marker (glyph + color) and the text color used for a change line.
fn change_marker(kind: &TodoChangeKind) -> (&'static str, Color, Color) {
    match kind {
        TodoChangeKind::CompletelyBlocked => ("✋", rgb(225, 165, 90), rgb(225, 165, 90)),
        TodoChangeKind::Added => ("+", rgb(100, 180, 100), rgb(190, 200, 195)),
        TodoChangeKind::Removed => ("-", rgb(200, 110, 100), rgb(120, 120, 125)),
        TodoChangeKind::StatusChanged { to, blocked } => {
            let (icon, color) = status_icon(to, *blocked);
            let text = if to == "completed" || to == "cancelled" {
                rgb(120, 120, 130)
            } else {
                rgb(190, 195, 205)
            };
            (icon, color, text)
        }
        TodoChangeKind::ContentEdited { status, blocked } => {
            let (icon, _) = status_icon(status, *blocked);
            (icon, rgb(150, 150, 160), rgb(180, 185, 195))
        }
    }
}

fn summary_text(diff: &TodoDiff) -> String {
    let mut parts: Vec<String> = Vec::new();
    if diff.to_completed > 0 {
        parts.push(format!("{} done", diff.to_completed));
    }
    if diff.to_in_progress > 0 {
        parts.push(format!("{} started", diff.to_in_progress));
    }
    if diff.reopened > 0 {
        parts.push(format!("{} reopened", diff.reopened));
    }
    if diff.to_cancelled > 0 {
        parts.push(format!("{} cancelled", diff.to_cancelled));
    }
    if diff.added > 0 {
        parts.push(format!("{} added", diff.added));
    }
    if diff.removed > 0 {
        parts.push(format!("{} removed", diff.removed));
    }
    if diff.edited > 0 {
        parts.push(format!("{} edited", diff.edited));
    }
    if parts.is_empty() {
        "updated".to_string()
    } else {
        parts.join(" · ")
    }
}

fn progress_span(diff: &TodoDiff) -> Span<'static> {
    Span::styled(
        format!("  ({}/{})", diff.completed, diff.total),
        Style::default().fg(rgb(120, 120, 135)),
    )
}

fn header_line(diff: &TodoDiff, width: u16) -> Line<'static> {
    let spans = vec![
        Span::styled("  ↳ ", Style::default().fg(dim_color())),
        Span::styled(summary_text(diff), Style::default().fg(rgb(150, 155, 170))),
        progress_span(diff),
    ];
    super::truncate_line_with_ellipsis_to_width(&Line::from(spans), width as usize)
}

fn change_line(change: &TodoChange, indent: &str, width: u16) -> Line<'static> {
    let (glyph, glyph_color, text_color) = change_marker(&change.kind);
    let spans = vec![
        Span::raw(indent.to_string()),
        Span::styled(format!("{} ", glyph), Style::default().fg(glyph_color)),
        Span::styled(change.content.clone(), Style::default().fg(text_color)),
    ];
    super::truncate_line_with_ellipsis_to_width(&Line::from(spans), width as usize)
}

/// Build the delta lines to inject below a `todo` tool message. Returns an empty
/// vec when nothing meaningful changed (reads, no-op writes).
pub(super) fn render_todo_change_lines(
    prev: Option<&[TodoItem]>,
    next: &[TodoItem],
    width: u16,
) -> Vec<Line<'static>> {
    let diff = compute_diff(prev, next);
    if diff.changes.is_empty() {
        return Vec::new();
    }

    // Form A: collapse to a single line.
    if !diff.is_substantive() {
        if diff.changes.len() == 1 {
            let change = &diff.changes[0];
            let (glyph, glyph_color, text_color) = change_marker(&change.kind);
            let spans = vec![
                Span::styled("  ↳ ", Style::default().fg(dim_color())),
                Span::styled(format!("{} ", glyph), Style::default().fg(glyph_color)),
                Span::styled(change.content.clone(), Style::default().fg(text_color)),
                progress_span(&diff),
            ];
            return vec![super::truncate_line_with_ellipsis_to_width(
                &Line::from(spans),
                width as usize,
            )];
        }
        return vec![header_line(&diff, width)];
    }

    // Form B: header plus one line per changed item (capped).
    let mut lines = vec![header_line(&diff, width)];
    let indent = "    ";
    let shown = diff.changes.len().min(MAX_CHANGE_LINES);
    for change in diff.changes.iter().take(shown) {
        lines.push(change_line(change, indent, width));
    }
    if diff.changes.len() > shown {
        let remaining = diff.changes.len() - shown;
        lines.push(super::truncate_line_with_ellipsis_to_width(
            &Line::from(vec![
                Span::raw(indent.to_string()),
                Span::styled(
                    format!("+{} more", remaining),
                    Style::default().fg(rgb(110, 110, 120)),
                ),
            ]),
            width as usize,
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_blocker_changes_are_visible_and_width_safe() {
        let before = todo("1", "Connect", "pending");
        let mut after = before.clone();
        after.completely_blocked = Some(crate::todo::TodoCompleteBlocker {
            reason: "Only the owner can approve".into(),
        });
        let lines =
            render_todo_change_lines(Some(std::slice::from_ref(&before)), &[after.clone()], 200);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("✋ Completely blocked: Only the owner can approve"));
        assert!(text.contains("Only the owner can approve"));
        for width in 0..100 {
            assert!(
                render_todo_change_lines(
                    Some(std::slice::from_ref(&before)),
                    &[after.clone()],
                    width
                )
                .iter()
                .all(|line| line.width() <= usize::from(width))
            );
        }
        assert!(render_todo_change_lines(Some(&[after.clone()]), &[after.clone()], 200).is_empty());
        let cleared = render_todo_change_lines(Some(&[after.clone()]), &[before], 200);
        assert!(!cleared.is_empty());
        assert!(!cleared.iter().any(|line| line.to_string().contains('✋')));
        after.status = "completed".into();
        assert!(
            !render_todo_change_lines(None, &[after], 200)
                .iter()
                .any(|line| line.to_string().contains('✋'))
        );
    }

    fn parse(input: serde_json::Value) -> Option<Vec<TodoItem>> {
        todos_from_tool_input(&ToolCall {
            input,
            ..Default::default()
        })
    }

    #[test]
    fn nested_input_inherits_parents_and_preserves_order() {
        let item = |id: &str| serde_json::to_value(todo(id, id, "pending")).unwrap();
        let parsed = parse(serde_json::json!({"phases": [
            {"phase": 1, "lanes": [
                {"lane": "  parser  ", "items": [item("a"), item("b")]},
                {"lane": "tests", "items": [item("c")]}
            ]},
            {"phase": 2, "lanes": [{"lane": "ship", "after": ["a"], "items": [item("d")]}]}
        ]}))
        .unwrap();
        assert_eq!(
            parsed.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c", "d"]
        );
        assert_eq!(
            parsed.iter().map(|t| t.stage).collect::<Vec<_>>(),
            [Some(1), Some(1), Some(1), Some(2)]
        );
        assert_eq!(parsed[3].lane_after, Some(vec!["a".to_string()]));
        assert!(parsed[..3].iter().all(|todo| todo.lane_after.is_none()));
        assert_eq!(
            parsed
                .iter()
                .map(|t| t.group.as_deref())
                .collect::<Vec<_>>(),
            [Some("parser"), Some("parser"), Some("tests"), Some("ship")]
        );
    }

    #[test]
    fn legacy_input_remains_compatible_with_nested_deltas() {
        let mut original = todo("a", "Task", "pending");
        original.stage = Some(1);
        original.group = Some("work".into());
        let previous = parse(serde_json::json!({"todos": [original]})).unwrap();
        let next = parse(serde_json::json!({"phases": [{"phase": 1, "lanes": [
            {"lane": "work", "items": [todo("a", "Task", "completed")]}
        ]}]}))
        .unwrap();
        assert_eq!(previous[0].stage, next[0].stage);
        assert_eq!(previous[0].group, next[0].group);
        let diff = compute_diff(Some(&previous), &next);
        assert_eq!(diff.to_completed, 1);
        assert_eq!(diff.added, 0);
        assert_eq!(diff.removed, 0);
    }

    #[test]
    fn malformed_nested_input_is_not_a_write() {
        for input in [
            serde_json::json!({"phases": {}}),
            serde_json::json!({"phases": [null]}),
            serde_json::json!({"phases": [{"phase": 1}]}),
            serde_json::json!({"phases": [{"phase": 0, "lanes": []}]}),
            serde_json::json!({"phases": [{"phase": 1, "lanes": []}]}),
            serde_json::json!({"phases": [{"phase": 1, "lanes": [{"lane": "work", "items": []}]}]}),
            serde_json::json!({"phases": [{"phase": 1, "lanes": [{"lane": "  ", "items": [todo("a", "Task", "pending")]}]}]}),
            serde_json::json!({"phases": [{"phase": 1, "lanes": [{"lane": 5, "items": []}]}]}),
            serde_json::json!({"phases": [{"phase": 1, "lanes": [{"lane": "work", "items": [null]}]}]}),
        ] {
            assert!(parse(input).is_none());
        }
    }

    #[test]
    fn read_calls_and_empty_writes_remain_distinct() {
        assert!(parse(serde_json::json!({})).is_none());
        assert!(parse(serde_json::json!({"phases": null, "todos": null})).is_none());
        assert_eq!(parse(serde_json::json!({"phases": []})), Some(vec![]));
        assert_eq!(parse(serde_json::json!({"todos": []})), Some(vec![]));
    }

    fn todo(id: &str, content: &str, status: &str) -> TodoItem {
        TodoItem {
            id: id.to_string(),
            content: content.to_string(),
            status: status.to_string(),
            priority: "medium".to_string(),
            group: None,
            lane_after: None,
            lane_owner: None,
            confidence: None,
            completion_confidence: None,
            confidence_history: Vec::new(),
            external_blocker: None,
            completely_blocked: None,
            waiting_on: Vec::new(),
            blocked_by: Vec::new(),
            assigned_to: None,
            stage: None,
            details: None,
        }
    }

    #[test]
    fn first_write_is_substantive_and_counts_all_added() {
        let next = vec![todo("1", "A", "pending"), todo("2", "B", "in_progress")];
        let diff = compute_diff(None, &next);
        assert!(diff.is_first);
        assert!(diff.is_substantive());
        assert_eq!(diff.added, 2);
        assert_eq!(diff.changes.len(), 2);
    }

    #[test]
    fn single_status_flip_is_form_a() {
        let prev = vec![todo("1", "A", "pending"), todo("2", "B", "pending")];
        let next = vec![todo("1", "A", "in_progress"), todo("2", "B", "pending")];
        let diff = compute_diff(Some(&prev), &next);
        assert!(!diff.is_substantive());
        assert_eq!(diff.status_changes, 1);
        assert_eq!(diff.to_in_progress, 1);
        let lines = render_todo_change_lines(Some(&prev), &next, 80);
        assert_eq!(lines.len(), 1, "form A should be a single line");
    }

    #[test]
    fn two_status_changes_is_form_b() {
        let prev = vec![todo("1", "A", "pending"), todo("2", "B", "in_progress")];
        let next = vec![todo("1", "A", "in_progress"), todo("2", "B", "completed")];
        let diff = compute_diff(Some(&prev), &next);
        assert!(diff.is_substantive());
        let lines = render_todo_change_lines(Some(&prev), &next, 80);
        // header + 2 item lines
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn add_and_remove_detected() {
        let prev = vec![todo("1", "A", "pending"), todo("2", "B", "pending")];
        let next = vec![todo("1", "A", "pending"), todo("3", "C", "pending")];
        let diff = compute_diff(Some(&prev), &next);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);
        assert!(diff.is_substantive());
    }

    #[test]
    fn no_change_yields_no_lines() {
        let prev = vec![todo("1", "A", "pending")];
        let next = vec![todo("1", "A", "pending")];
        let lines = render_todo_change_lines(Some(&prev), &next, 80);
        assert!(lines.is_empty());
    }

    #[test]
    fn content_edit_is_form_a() {
        let prev = vec![todo("1", "A", "pending")];
        let next = vec![todo("1", "A edited", "pending")];
        let diff = compute_diff(Some(&prev), &next);
        assert_eq!(diff.edited, 1);
        assert!(!diff.is_substantive());
        let lines = render_todo_change_lines(Some(&prev), &next, 80);
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn change_block_caps_at_max_lines() {
        let next: Vec<TodoItem> = (0..10)
            .map(|i| todo(&i.to_string(), &format!("item {i}"), "pending"))
            .collect();
        let lines = render_todo_change_lines(None, &next, 80);
        // header + MAX_CHANGE_LINES items + "+N more"
        assert_eq!(lines.len(), 1 + MAX_CHANGE_LINES + 1);
    }

    #[test]
    fn named_phases_shorthands_and_incremental_patches_render_changes() {
        let initial = parse(serde_json::json!({
            "phases": [
                {
                    "lane": "setup",
                    "items": [
                        {"name": "Inspect", "description": "Read files", "status": "pending", "priority": "high", "confidence": "plausible"}
                    ]
                },
                {
                    "phase": "2",
                    "lanes": [{
                        "lane": "ship",
                        "dependencies": ["Inspect"],
                        "items": [
                            {"name": "Verify", "status": "pending", "priority": "high", "confidence": "plausible"}
                        ]
                    }]
                }
            ]
        }))
        .expect("named shorthand phases should parse");
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].content, "Inspect");
        assert_eq!(initial[0].details.as_deref(), Some("Read files"));
        assert_eq!(initial[0].stage, Some(1));
        assert_eq!(initial[0].group.as_deref(), Some("setup"));
        assert_eq!(initial[1].content, "Verify");
        assert_eq!(initial[1].stage, Some(2));
        assert_eq!(initial[1].lane_after, Some(vec!["Inspect".to_string()]));

        // Incremental update + add + remove on top of `initial`
        let patched = apply_display_patch(
            Some(&initial),
            &ToolCall {
                input: serde_json::json!({
                    "update": [{"name": "Inspect", "status": "completed"}],
                    "add": [{"name": "Follow-up", "after": "Inspect", "status": "in_progress", "priority": "high", "confidence": "plausible"}],
                    "remove": ["Verify"]
                }),
                ..Default::default()
            },
        )
        .expect("patch should apply");
        assert_eq!(patched.len(), 2);
        assert_eq!(patched[0].status, "completed");
        assert_eq!(patched[1].content, "Follow-up");
        assert_eq!(patched[1].stage, Some(1));
        assert_eq!(patched[1].group.as_deref(), Some("setup"));
        let diff = compute_diff(Some(&initial), &patched);
        assert_eq!(diff.to_completed, 1);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);
    }

    #[test]
    fn parse_display_todo_item_supports_public_todos_output_shape() {
        let item = parse_display_todo_item(serde_json::json!({
            "name": "Ship fix",
            "description": "Verify all products",
            "status": "in_progress",
            "priority": "high",
            "stage": 1,
            "group": "main",
            "lane_dependencies": ["Inspect"]
        }))
        .expect("public todo output item should parse");
        assert_eq!(item.id, "Ship fix");
        assert_eq!(item.content, "Ship fix");
        assert_eq!(item.details.as_deref(), Some("Verify all products"));
        assert_eq!(item.lane_after, Some(vec!["Inspect".to_string()]));
    }
}
