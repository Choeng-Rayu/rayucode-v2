//! Model-facing names are resolved at the tool boundary. Storage and swarm keep IDs.
use super::*;

/// Keep the existing leniency for providers that stringify tool arguments.
/// Item fields where an explicit null is a documented "clear" instruction.
const NULL_CLEARS: &[&str] = &[
    "completely_blocked",
    "external_blocker",
    "lane_dependencies",
    "lane_after",
    "waiting_on",
];

fn parse_positive_phase_string(value: &mut Value) {
    if let Value::String(raw) = value {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && trimmed.chars().all(|c| c.is_ascii_digit())
            && let Ok(parsed) = trimmed.parse::<u64>()
            && parsed > 0
            && parsed <= u32::MAX as u64
        {
            *value = json!(parsed);
        }
    }
}

/// Normalize unambiguous model shorthands inside `phases` before name lookup
/// and structural validation run:
/// - stringified JSON phase/lane objects
/// - stringified positive integers like `"phase": "1"`
/// - `{"lanes": [...]}` missing `"phase"` (assigned the next sequential phase)
/// - single-lane shorthand `{"lane": "...", "items": [...]}` (with or without
///   `"phase"`), wrapped into `{"phase": N, "lanes": [{...}]}`
fn normalize_phase_shorthands(phases: &mut Vec<Value>) {
    const SHORTHAND_KEYS: &[&str] = &["phase", "lane", "items", "dependencies", "after", "owner"];
    let mut normalized: Vec<(Value, bool)> = Vec::with_capacity(phases.len());
    let mut next_phase = 1u64;

    for mut entry in std::mem::take(phases) {
        if let Value::String(raw) = &entry
            && let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(raw.trim())
        {
            entry = parsed;
        }
        let Some(fields) = entry.as_object_mut() else {
            normalized.push((entry, false));
            continue;
        };
        if let Some(phase) = fields.get_mut("phase") {
            parse_positive_phase_string(phase);
        }

        if fields.contains_key("lanes") {
            if let Some(lanes) = fields.get_mut("lanes").and_then(Value::as_array_mut) {
                for lane in lanes {
                    if let Value::String(raw) = lane
                        && let Ok(parsed @ Value::Object(_)) =
                            serde_json::from_str::<Value>(raw.trim())
                    {
                        *lane = parsed;
                    }
                }
            }
            if !fields.contains_key("phase")
                && fields.len() == 1
                && fields
                    .get("lanes")
                    .and_then(Value::as_array)
                    .is_some_and(|lanes| !lanes.is_empty())
            {
                fields.insert("phase".into(), json!(next_phase));
                next_phase = next_phase.saturating_add(1);
            } else if let Some(n) = fields
                .get("phase")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0 && *n <= u32::MAX as u64)
            {
                next_phase = next_phase.max(n.saturating_add(1));
            }
            normalized.push((entry, false));
            continue;
        }

        if fields.contains_key("lane")
            && fields.contains_key("items")
            && fields
                .keys()
                .all(|key| SHORTHAND_KEYS.contains(&key.as_str()))
        {
            let mut lane_fields = std::mem::take(fields);
            let explicit_phase = lane_fields.remove("phase");
            let has_explicit_phase = explicit_phase.is_some();
            let phase_value = match explicit_phase {
                Some(value) => {
                    if let Some(n) = value.as_u64().filter(|n| *n > 0 && *n <= u32::MAX as u64) {
                        next_phase = next_phase.max(n.saturating_add(1));
                    }
                    value
                }
                None => {
                    let assigned = next_phase;
                    next_phase = next_phase.saturating_add(1);
                    json!(assigned)
                }
            };
            let lane_obj = Value::Object(lane_fields);
            if has_explicit_phase
                && let Some(n) = phase_value
                    .as_u64()
                    .filter(|n| *n > 0 && *n <= u32::MAX as u64)
                && let Some((prev_entry, true)) = normalized.last_mut()
                && prev_entry.get("phase").and_then(Value::as_u64) == Some(n)
                && let Some(lanes) = prev_entry.get_mut("lanes").and_then(Value::as_array_mut)
            {
                lanes.push(lane_obj);
                continue;
            }
            let mut phase_obj = serde_json::Map::new();
            phase_obj.insert("phase".into(), phase_value);
            phase_obj.insert("lanes".into(), Value::Array(vec![lane_obj]));
            normalized.push((Value::Object(phase_obj), has_explicit_phase));
            continue;
        }

        if let Some(n) = fields
            .get("phase")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0 && *n <= u32::MAX as u64)
        {
            next_phase = next_phase.max(n.saturating_add(1));
        }
        normalized.push((entry, false));
    }

    *phases = normalized.into_iter().map(|(value, _)| value).collect();
}

pub(super) fn normalize_containers(input: &mut Value) {
    *input = normalize_todo_input(std::mem::take(input));
    // A stringified `phases` (including the literal "null") is the same
    // provider quirk `normalize_todo_input` already absorbs for `todos`.
    if let Some(phases) = input.get_mut("phases") {
        if let Value::String(raw) = phases {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                *phases = Value::Null;
            } else if let Ok(parsed @ (Value::Array(_) | Value::Null)) =
                serde_json::from_str::<Value>(trimmed)
            {
                *phases = parsed;
            }
        }
        if let Some(entries) = phases.as_array_mut() {
            normalize_phase_shorthands(entries);
        }
    }
    for key in ["update", "add", "remove"] {
        let Some(value) = input.get_mut(key) else {
            continue;
        };
        if let Value::String(raw) = value {
            if raw.trim().is_empty() {
                *value = Value::Null;
            } else if let Ok(parsed) = serde_json::from_str::<Value>(raw.trim()) {
                *value = parsed;
            }
        }
        if value.is_object() {
            *value = Value::Array(vec![std::mem::take(value)]);
        }
        if key != "remove"
            && let Some(items) = value.as_array_mut()
        {
            for item in items {
                if let Value::String(raw) = item
                    && let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(raw.trim())
                {
                    *item = parsed;
                }
                // Strict-schema providers send every optional field as null.
                // Null means "omitted" except where it documents a clear.
                if let Some(fields) = item.as_object_mut() {
                    fields.retain(|key, value| {
                        !value.is_null() || NULL_CLEARS.contains(&key.as_str())
                    });
                    for phase_key in ["phase", "stage", "wave"] {
                        if let Some(phase) = fields.get_mut(phase_key) {
                            parse_positive_phase_string(phase);
                        }
                    }
                }
            }
        }
    }
    drop_unused_lists(input);
}

/// Some providers send every schema field on every call, with `[]` for the ones
/// they do not use. An empty edit list edits nothing, so it marks that pattern:
/// drop it along with every other empty list in the call. Otherwise it would
/// conflict with `phases`, or an unused `phases`/`goals` would clear the plan.
/// Without that marker, `phases: []` still clears and `todos: []` still
/// conflicts with a real edit.
fn drop_unused_lists(input: &mut Value) {
    let Some(fields) = input.as_object_mut() else {
        return;
    };
    let is_empty = |value: &Value| value.as_array().is_some_and(|items| items.is_empty());
    if ["update", "add", "remove"]
        .iter()
        .any(|key| fields.get(*key).is_some_and(is_empty))
    {
        for key in ["update", "add", "remove", "phases", "todos", "goals"] {
            if fields.get(key).is_some_and(is_empty) {
                fields.remove(key);
            }
        }
    }
}

pub(super) fn uses_names(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.contains_key("name") || fields.values().any(uses_names),
        Value::Array(items) => items.iter().any(uses_names),
        _ => false,
    }
}

fn task_name(todo: &Value) -> Option<&str> {
    todo.get("content").and_then(Value::as_str)
}

fn format_existing_names_hint(todos: &[Value]) -> String {
    const MAX_SHOWN: usize = 8;
    let names: Vec<&str> = todos.iter().filter_map(task_name).collect();
    if names.is_empty() {
        return " (todo list is empty; initialize with phases first)".to_string();
    }
    let shown: Vec<String> = names
        .iter()
        .take(MAX_SHOWN)
        .map(|name| format!("{name:?}"))
        .collect();
    let extra = if names.len() > MAX_SHOWN {
        format!(", ... (+{} more)", names.len() - MAX_SHOWN)
    } else {
        String::new()
    };
    format!(
        "; existing names: [{}{extra}] (use exact name or call todo({{}}) to inspect)",
        shown.join(", ")
    )
}

fn resolve_name(todos: &[Value], name: &str) -> Result<String> {
    let mut matches = todos.iter().filter(|todo| task_name(todo) == Some(name));
    let todo = matches.next().ok_or_else(|| {
        anyhow::anyhow!(
            "unknown todo name {name:?}{}",
            format_existing_names_hint(todos)
        )
    })?;
    if matches.next().is_some() {
        bail!("ambiguous todo name {name:?}; task names must be unique within the plan");
    }
    todo.get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("stored todo {name:?} has no internal ID"))
}

fn normalize_item(item: &mut Value, previous: &[Value]) -> Result<bool> {
    let Some(fields) = item.as_object_mut() else {
        return Ok(false);
    };
    let Some(name) = fields.remove("name") else {
        return Ok(false);
    };
    let name = name
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow::anyhow!("todo name must be a nonempty string"))?;
    if fields.contains_key("id") || fields.contains_key("content") || fields.contains_key("details")
    {
        bail!("use name/description without id/content/details for named todos");
    }
    let id = if previous.iter().any(|todo| task_name(todo) == Some(name)) {
        resolve_name(previous, name)?
    } else {
        format!("todo_{}", uuid::Uuid::new_v4().simple())
    };
    fields.insert("id".into(), json!(id));
    fields.insert("content".into(), json!(name));
    if let Some(description) = fields.remove("description") {
        fields.insert("details".into(), description);
    }
    Ok(true)
}

fn resolve_dependencies(value: &mut Value, catalog: &[Value]) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let names = value
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("todo prerequisites must be an array of names"))?;
    for name in names {
        let id = resolve_name(
            catalog,
            name.as_str()
                .ok_or_else(|| anyhow::anyhow!("todo prerequisite must be a name string"))?,
        )?;
        *name = json!(id);
    }
    Ok(())
}

/// Accept legacy calls unchanged, but never expose legacy keys in the schema.
/// Name-based references are resolved before the existing atomic patch pipeline.
pub(super) fn normalize_public_input(input: &mut Value, previous: &[Value]) -> Result<()> {
    normalize_containers(input);
    // Public dependency names differ from the persisted legacy representation.
    fn rename_field(value: &mut Value, public: &str, internal: &str) -> Result<()> {
        if let Some(fields) = value.as_object_mut() {
            if fields.contains_key(public) && fields.contains_key(internal) {
                bail!("use {public}, not both {public} and {internal}");
            }
            if let Some(dependencies) = fields.remove(public) {
                fields.insert(internal.into(), dependencies);
            }
        }
        Ok(())
    }
    if let Some(phases) = input.get_mut("phases").and_then(Value::as_array_mut) {
        for phase in phases {
            if let Some(lanes) = phase.get_mut("lanes").and_then(Value::as_array_mut) {
                for lane in lanes {
                    rename_field(lane, "dependencies", "after")?;
                }
            }
        }
    }
    for key in ["todos", "add", "update"] {
        if let Some(items) = input.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                rename_field(item, "lane_dependencies", "lane_after")?;
            }
        }
    }
    let mut catalog = previous.to_vec();
    let mut named = false;
    let mut replacement = Vec::new();
    if let Some(phases) = input.get_mut("phases").and_then(Value::as_array_mut) {
        for phase in phases {
            if let Some(lanes) = phase.get_mut("lanes").and_then(Value::as_array_mut) {
                for lane in lanes {
                    if let Some(items) = lane.get_mut("items").and_then(Value::as_array_mut) {
                        for item in items {
                            named |= normalize_item(item, previous)?;
                            replacement.push(item.clone());
                        }
                    }
                }
            }
        }
        catalog = replacement;
    } else if let Some(items) = input.get_mut("todos").and_then(Value::as_array_mut) {
        for item in items.iter_mut() {
            named |= normalize_item(item, previous)?;
        }
        catalog = items.clone();
    }
    if let Some(adds) = input.get_mut("add").and_then(Value::as_array_mut) {
        for item in adds {
            named |= normalize_item(item, &[])?;
            catalog.push(item.clone());
        }
    }
    if let Some(updates) = input.get("update").and_then(Value::as_array) {
        named |= updates.iter().any(|item| item.get("name").is_some());
    }
    // remove has no item object, so distinguish the public form from legacy IDs.
    if let Some(removes) = input.get("remove").and_then(Value::as_array) {
        named |= removes.iter().filter_map(Value::as_str).any(|name| {
            previous.iter().any(|todo| task_name(todo) == Some(name))
                || !previous
                    .iter()
                    .any(|todo| todo.get("id").and_then(Value::as_str) == Some(name))
        });
    }
    if !named {
        return Ok(());
    }
    validate_unique_names(&catalog)?;
    if let Some(phases) = input.get_mut("phases").and_then(Value::as_array_mut) {
        for phase in phases {
            if let Some(lanes) = phase.get_mut("lanes").and_then(Value::as_array_mut) {
                for lane in lanes {
                    if let Some(after) = lane.get_mut("after") {
                        resolve_dependencies(after, &catalog)?;
                    }
                }
            }
        }
    }
    for key in ["todos", "add"] {
        if let Some(items) = input.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                if let Some(after) = item.get_mut("lane_after") {
                    resolve_dependencies(after, &catalog)?;
                }
                if key == "add"
                    && let Some(after) = item.get_mut("after").filter(|value| !value.is_null())
                {
                    *after = json!(resolve_name(
                        &catalog,
                        after
                            .as_str()
                            .ok_or_else(|| anyhow::anyhow!("after must be a todo name"))?
                    )?);
                }
            }
        }
    }
    // All references use names at the beginning of the call, plus additions.
    // Renaming a prerequisite never changes its stored dependency identity.
    let reference_catalog = catalog.clone();
    if let Some(updates) = input.get_mut("update").and_then(Value::as_array_mut) {
        for update in updates {
            let Some(fields) = update.as_object_mut() else {
                continue;
            };
            if let Some(name) = fields.remove("name") {
                if fields.contains_key("id")
                    || fields.contains_key("content")
                    || fields.contains_key("details")
                {
                    bail!("named updates must not include id/content/details");
                }
                let name = name
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("update name must be a string"))?;
                let id = resolve_name(previous, name)?;
                fields.insert("id".into(), json!(id));
                if let Some(description) = fields.remove("description") {
                    fields.insert("details".into(), description);
                }
                if let Some(rename) = fields.remove("rename_to").filter(|value| !value.is_null()) {
                    let rename = rename
                        .as_str()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .ok_or_else(|| anyhow::anyhow!("rename_to must be a nonempty name"))?;
                    let target = catalog
                        .iter_mut()
                        .find(|todo| todo.get("id").and_then(Value::as_str) == Some(&id))
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "send a replacement plan or incremental edits, not both"
                            )
                        })?;
                    target["content"] = json!(rename);
                    fields.insert("content".into(), json!(rename));
                }
                if let Some(after) = fields.get_mut("lane_after") {
                    resolve_dependencies(after, &reference_catalog)?;
                }
            }
        }
    }
    if let Some(removes) = input.get_mut("remove").and_then(Value::as_array_mut) {
        for name in removes {
            *name = json!(resolve_name(
                previous,
                name.as_str()
                    .ok_or_else(|| anyhow::anyhow!("remove entries must be todo names"))?
            )?);
        }
    }
    validate_unique_names(&catalog)?;
    Ok(())
}

fn validate_unique_names(todos: &[Value]) -> Result<()> {
    let mut names = std::collections::HashSet::new();
    for todo in todos {
        let name = task_name(todo)
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("todo name must be nonempty"))?;
        if !names.insert(name) {
            bail!(
                "duplicate todo name {name:?}; names must be unique within the plan (use `update` to modify an existing task instead of `add`)"
            )
        }
    }
    Ok(())
}

pub(super) fn public_todos(todos: &[TodoItem]) -> Result<Value> {
    let mut value = serde_json::to_value(todos)?;
    if let Some(items) = value.as_array_mut() {
        for item in items {
            let fields = item
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("Serialized todo must be an object"))?;
            fields.remove("id");
            if let Some(name) = fields.remove("content") {
                fields.insert("name".into(), name);
            }
            if let Some(description) = fields.remove("details") {
                fields.insert("description".into(), description);
            }
            if let Some(after) = fields.get_mut("lane_after").and_then(Value::as_array_mut) {
                for id in after {
                    if let Some(todo) = todos
                        .iter()
                        .find(|todo| Some(todo.id.as_str()) == id.as_str())
                    {
                        *id = json!(todo.content);
                    }
                }
            }
            if let Some(dependencies) = fields.remove("lane_after") {
                fields.insert("lane_dependencies".into(), dependencies);
            }
        }
    }
    Ok(value)
}
