use super::notebook::{
    NotebookCellType, NotebookEditMode, NotebookEditRequest, apply_notebook_edit,
    generate_cell_diff,
};
use super::{Tool, ToolContext, ToolOutput};
use crate::bus::{Bus, BusEvent, FileOp, FileTouch};
use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

const FILE_TOUCH_PREVIEW_MAX_LINES: usize = 6;
const FILE_TOUCH_PREVIEW_MAX_BYTES: usize = 240;

pub struct NotebookEditTool;

impl NotebookEditTool {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
struct NotebookEditInput {
    #[serde(default)]
    intent: Option<String>,
    #[serde(alias = "file_path")]
    notebook_path: String,
    #[serde(default)]
    cell_id: Option<String>,
    #[serde(default)]
    new_source: Option<String>,
    #[serde(default)]
    cell_type: Option<String>,
    #[serde(default)]
    edit_mode: Option<String>,
}

#[async_trait]
impl Tool for NotebookEditTool {
    fn name(&self) -> &str {
        "notebook_edit"
    }

    fn description(&self) -> &str {
        "Edit a Jupyter notebook (.ipynb) cell by cell_id: replace content, insert after a cell, or delete."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["notebook_path", "new_source"],
            "properties": {
                "intent": super::intent_schema_property(),
                "notebook_path": {
                    "type": "string",
                    "description": "Path to the .ipynb notebook file."
                },
                "cell_id": {
                    "type": "string",
                    "description": "Cell ID or cell-N index. For insert, inserts after this cell (or at start if omitted)."
                },
                "new_source": {
                    "type": "string",
                    "description": "New source for the cell (empty string for delete)."
                },
                "cell_type": {
                    "type": "string",
                    "enum": ["code", "markdown"],
                    "description": "Cell type (code or markdown). Required for insert; defaults to current type for replace."
                },
                "edit_mode": {
                    "type": "string",
                    "enum": ["replace", "insert", "delete"],
                    "description": "Edit operation: replace (default), insert, or delete."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let params: NotebookEditInput = serde_json::from_value(input)?;
        if params.notebook_path.trim().is_empty() {
            bail!("notebook_path must not be empty.");
        }
        let edit_mode = match params
            .edit_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => NotebookEditMode::parse(raw)?,
            None => NotebookEditMode::Replace,
        };
        let cell_type = match params
            .cell_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(NotebookCellType::parse(raw)?),
            None => None,
        };

        let path = ctx.resolve_path(Path::new(&params.notebook_path));
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ipynb"))
        {
            bail!(
                "File must be a Jupyter notebook (.ipynb file): '{}'. For editing other file types, use `edit`, `write`, or `apply_patch`.",
                params.notebook_path
            );
        }

        if edit_mode == NotebookEditMode::Insert && cell_type.is_none() {
            bail!("cell_type ('code' or 'markdown') is required when using edit_mode='insert'.");
        }
        if edit_mode != NotebookEditMode::Insert
            && params
                .cell_id
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
        {
            bail!(
                "cell_id must be specified when edit_mode is '{}'.",
                edit_mode.as_str()
            );
        }

        if !path.exists() {
            return Err(anyhow!(
                "Notebook file does not exist: {}",
                params.notebook_path
            ));
        }
        if path.is_dir() {
            bail!(
                "Path is a directory, not a Jupyter notebook file: {}",
                params.notebook_path
            );
        }

        let _lock = super::file_lock::lock(&path).await;
        let before_mode = super::file_changes::read_unix_mode(&path);
        let original_content = tokio::fs::read_to_string(&path).await?;

        let outcome = apply_notebook_edit(
            &original_content,
            NotebookEditRequest {
                cell_id: params.cell_id.as_deref(),
                new_source: params.new_source.as_deref(),
                cell_type,
                edit_mode,
            },
        )?;

        tokio::fs::write(&path, &outcome.updated_content).await?;
        super::edit_stats::record(&ctx, &original_content, &outcome.updated_content, false).await;
        super::file_changes::record_modified(
            &ctx,
            &path,
            original_content.as_bytes(),
            before_mode,
            outcome.updated_content.as_bytes(),
        )
        .await;

        let cell_diff = match outcome.edit_mode {
            NotebookEditMode::Replace => {
                generate_cell_diff(&outcome.old_source, &outcome.new_source)
            }
            NotebookEditMode::Insert => generate_cell_diff("", &outcome.new_source),
            NotebookEditMode::Delete => generate_cell_diff(&outcome.old_source, ""),
        };

        let intent = params
            .intent
            .clone()
            .filter(|value| !value.trim().is_empty());

        let touch_summary = match outcome.edit_mode {
            NotebookEditMode::Replace => format!(
                "replaced {} cell {} (index {})",
                outcome.cell_type, outcome.cell_id, outcome.cell_index
            ),
            NotebookEditMode::Insert => format!(
                "inserted {} cell {} at index {}",
                outcome.cell_type, outcome.cell_id, outcome.cell_index
            ),
            NotebookEditMode::Delete => format!(
                "deleted {} cell {} at index {}",
                outcome.cell_type, outcome.cell_id, outcome.cell_index
            ),
        };

        Bus::global().publish(BusEvent::FileTouch(FileTouch {
            session_id: ctx.session_id.clone(),
            path: path.to_path_buf(),
            op: FileOp::Edit,
            intent,
            summary: Some(touch_summary),
            detail: build_file_touch_preview(&cell_diff),
        }));

        let header = match outcome.edit_mode {
            NotebookEditMode::Replace => format!(
                "Edited {}: replaced {} cell {} (index {}, {}, {} cells total)",
                params.notebook_path,
                outcome.cell_type,
                outcome.cell_id,
                outcome.cell_index,
                outcome.language,
                outcome.total_cells
            ),
            NotebookEditMode::Insert => format!(
                "Edited {}: inserted {} cell {} at index {} ({}, {} cells total)",
                params.notebook_path,
                outcome.cell_type,
                outcome.cell_id,
                outcome.cell_index,
                outcome.language,
                outcome.total_cells
            ),
            NotebookEditMode::Delete => format!(
                "Edited {}: deleted {} cell {} from index {} ({}, {} cells remaining)",
                params.notebook_path,
                outcome.cell_type,
                outcome.cell_id,
                outcome.cell_index,
                outcome.language,
                outcome.total_cells
            ),
        };

        let body = if cell_diff.is_empty() {
            header
        } else {
            format!("{header}\n{cell_diff}")
        };

        let output = ToolOutput::new(body)
            .with_title(params.notebook_path.clone())
            .with_metadata(json!({
                "notebook_path": params.notebook_path,
                "cell_id": outcome.cell_id,
                "cell_index": outcome.cell_index,
                "cell_type": outcome.cell_type,
                "language": outcome.language,
                "edit_mode": outcome.edit_mode.as_str(),
                "total_cells": outcome.total_cells,
            }));

        Ok(super::file_diff::attach(
            output,
            super::file_diff::unified(
                &params.notebook_path,
                &params.notebook_path,
                &original_content,
                &outcome.updated_content,
            ),
        ))
    }
}

fn build_file_touch_preview(diff: &str) -> Option<String> {
    let trimmed = diff.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut lines = trimmed.lines();
    let mut preview = lines
        .by_ref()
        .take(FILE_TOUCH_PREVIEW_MAX_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let mut truncated = lines.next().is_some();

    if preview.len() > FILE_TOUCH_PREVIEW_MAX_BYTES {
        preview = crate::util::truncate_str(&preview, FILE_TOUCH_PREVIEW_MAX_BYTES)
            .trim_end()
            .to_string();
        truncated = true;
    }

    if truncated {
        preview.push_str("\n…");
    }

    Some(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolExecutionMode;

    fn make_ctx(working_dir: std::path::PathBuf) -> ToolContext {
        ToolContext {
            session_id: "notebook-edit-test".to_string(),
            message_id: "msg-1".to_string(),
            tool_call_id: "call-1".to_string(),
            working_dir: Some(working_dir),
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::Direct,
        }
    }

    fn write_sample_notebook(dir: &Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        let nb = json!({
            "cells": [
                {
                    "cell_type": "markdown",
                    "id": "header-1",
                    "metadata": {},
                    "source": ["# Title\n", "Subtitle"]
                },
                {
                    "cell_type": "code",
                    "id": "code-1",
                    "execution_count": 5,
                    "metadata": {},
                    "outputs": [
                        {"output_type": "stream", "name": "stdout", "text": ["old output\n"]}
                    ],
                    "source": ["x = 1\n", "print(x)"]
                }
            ],
            "metadata": {
                "language_info": {"name": "python"}
            },
            "nbformat": 4,
            "nbformat_minor": 5
        });
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&nb).unwrap()),
        )
        .unwrap();
        path
    }

    #[test]
    fn schema_passes_all_provider_dialects_and_strict_mode() {
        let schema = NotebookEditTool::new().parameters_schema();
        assert_eq!(schema["required"], json!(["notebook_path", "new_source"]));

        for spec in rayucode_schema_dialect::registry::ALL {
            let normalized = rayucode_schema_dialect::dialect::apply(&schema, spec);
            assert_eq!(normalized["required"], schema["required"], "{}", spec.id);
            assert!(
                rayucode_schema_dialect::must_not_contain_unsupported_constructs(&normalized, spec)
                    .is_empty(),
                "{}",
                spec.id
            );
        }

        let strict = rayucode_provider_core::openai_schema::strict_normalize_schema(&schema);
        assert_eq!(strict["properties"]["notebook_path"]["type"], "string");
        assert_eq!(strict["properties"]["new_source"]["type"], "string");
    }

    #[tokio::test]
    async fn replace_insert_and_delete_cells_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let nb_path = write_sample_notebook(dir.path(), "analysis.ipynb");
        let tool = NotebookEditTool::new();
        let ctx = make_ctx(dir.path().to_path_buf());

        // 1. Replace code cell by ID (clears execution_count & outputs)
        let replaced = tool
            .execute(
                json!({
                    "notebook_path": "analysis.ipynb",
                    "cell_id": "code-1",
                    "new_source": "x = 42\nprint(x)"
                }),
                ctx.clone(),
            )
            .await
            .expect("replace should succeed");
        assert!(
            replaced
                .output
                .starts_with("Edited analysis.ipynb: replaced code cell code-1")
        );
        assert!(replaced.output.contains("1- x = 1"));
        assert!(replaced.output.contains("1+ x = 42"));
        assert!(replaced.output.contains("```diff"));
        assert_eq!(replaced.metadata.as_ref().unwrap()["cell_id"], "code-1");
        assert_eq!(replaced.metadata.as_ref().unwrap()["edit_mode"], "replace");
        assert!(replaced.metadata.as_ref().unwrap()["diff"].is_string());

        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&nb_path).unwrap()).unwrap();
        assert_eq!(parsed["cells"][1]["execution_count"], Value::Null);
        assert_eq!(parsed["cells"][1]["outputs"], json!([]));

        // 2. Insert a markdown cell after header-1
        let inserted = tool
            .execute(
                json!({
                    "notebook_path": nb_path.to_str().unwrap(),
                    "cell_id": "header-1",
                    "cell_type": "markdown",
                    "edit_mode": "insert",
                    "new_source": "## Inserted section"
                }),
                ctx.clone(),
            )
            .await
            .expect("insert should succeed");
        let new_id = inserted.metadata.as_ref().unwrap()["cell_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!new_id.is_empty());
        assert_eq!(inserted.metadata.as_ref().unwrap()["cell_index"], 1);
        assert_eq!(inserted.metadata.as_ref().unwrap()["total_cells"], 3);

        // 3. Delete the newly inserted cell (omitting new_source works cleanly)
        let deleted = tool
            .execute(
                json!({
                    "notebook_path": "analysis.ipynb",
                    "cell_id": new_id,
                    "edit_mode": "delete"
                }),
                ctx,
            )
            .await
            .expect("delete should succeed");
        assert!(deleted.output.contains("deleted markdown cell"));
        assert!(deleted.output.contains("1- ## Inserted section"));
        assert_eq!(deleted.metadata.as_ref().unwrap()["total_cells"], 2);
    }

    #[tokio::test]
    async fn rejects_non_ipynb_and_missing_files_with_clear_errors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("script.py"), "print(1)\n").unwrap();
        let tool = NotebookEditTool::new();
        let ctx = make_ctx(dir.path().to_path_buf());

        let non_nb = tool
            .execute(
                json!({
                    "notebook_path": "script.py",
                    "cell_id": "cell-0",
                    "new_source": "print(2)"
                }),
                ctx.clone(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(non_nb.contains(".ipynb"), "{non_nb}");

        let missing = tool
            .execute(
                json!({
                    "notebook_path": "missing.ipynb",
                    "cell_id": "cell-0",
                    "new_source": "x = 1"
                }),
                ctx,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(missing.contains("does not exist"), "{missing}");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn records_file_changes_for_undo_and_redo() {
        use crate::file_changes::{
            FileChangeActionKind, apply_action, begin_turn, snapshot_for_session,
        };

        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        struct HomeGuard(Option<std::ffi::OsString>);
        impl Drop for HomeGuard {
            fn drop(&mut self) {
                if let Some(prev) = self.0.take() {
                    crate::env::set_var("RAYU_HOME", prev);
                } else {
                    crate::env::remove_var("RAYU_HOME");
                }
            }
        }
        let _home = HomeGuard(std::env::var_os("RAYU_HOME"));
        crate::env::set_var("RAYU_HOME", home.path());

        let sid = "notebook_edit_undo_redo";
        begin_turn(sid);
        let nb_path = write_sample_notebook(ws.path(), "undo.ipynb");
        let original = std::fs::read_to_string(&nb_path).unwrap();

        let ctx = ToolContext {
            session_id: sid.into(),
            message_id: "m1".into(),
            tool_call_id: "tc1".into(),
            working_dir: Some(ws.path().to_path_buf()),
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::Direct,
        };

        NotebookEditTool::new()
            .execute(
                json!({
                    "notebook_path": "undo.ipynb",
                    "cell_id": "code-1",
                    "new_source": "x = 999"
                }),
                ctx,
            )
            .await
            .unwrap();

        let modified = std::fs::read_to_string(&nb_path).unwrap();
        assert_ne!(original, modified);
        let snap = snapshot_for_session(sid);
        assert!(snap.files.iter().any(|f| f.display_path == "undo.ipynb"));

        let undone = apply_action(sid, FileChangeActionKind::UndoAll, None, false).unwrap();
        assert!(undone.ok);
        assert_eq!(std::fs::read_to_string(&nb_path).unwrap(), original);

        let redone = apply_action(sid, FileChangeActionKind::RedoAll, None, false).unwrap();
        assert!(redone.ok);
        assert_eq!(std::fs::read_to_string(&nb_path).unwrap(), modified);
    }
}
