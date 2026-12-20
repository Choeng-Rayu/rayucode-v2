//! Lazy nested instruction attachment on `Read`.
//!
//! Mirrors Claude Code's `mods/agents-md/hooks/register.ts` and
//! `unseen-files.ts` in native Rust:
//! - Walks ancestor directories strictly below `project_root` down to the read
//!   file's parent, loading nested `AGENTS.md`, `CLAUDE.md`, `RAYU.md`,
//!   `.rayu/RAYU.md`, and `RAYU.local.md` in parent-to-child precedence order.
//! - Deduplicates against root instructions (canonical path + trimmed text),
//!   previously delivered nested instructions in the current compaction
//!   generation, duplicates within the walk, and the file currently being read.
//! - Appends `<nested-instructions path="...">...</nested-instructions>`
//!   strictly after numbered lines so `delivered_read_range_from_output` stays
//!   exact.
//! - Marks nested instructions as delivered ONLY after verifying the tags
//!   survived context-guard and parallel-wave truncation.

use super::{ToolContext, ToolOutput, exposure_store};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_NESTED_INSTRUCTION_FILE_CHARS: usize = 4_000;
const MAX_NESTED_INSTRUCTION_TOTAL_CHARS: usize = 8_000;
const PENDING_META_KEY: &str = "pending_nested_instructions";

const NESTED_NAMES: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    "RAYU.md",
    ".rayu/RAYU.md",
    "RAYU.local.md",
];

fn nested_instructions_disabled() -> bool {
    match std::env::var("RAYU_DISABLE_NESTED_INSTRUCTIONS") {
        Ok(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        ),
        Err(_) => false,
    }
}

fn is_whole_read_request(input: &Value) -> bool {
    input.get("offset").is_none()
        && input.get("limit").is_none()
        && input.get("start_line").is_none()
        && input.get("end_line").is_none()
}

/// Inspect ancestor subdirectories strictly below `project_root` and append
/// any unseen nested instruction files after the read output's numbered lines.
///
/// Delivery tracking is deferred to [`confirm_delivered_nested_instructions`]
/// so truncated or withheld reads never mark unseen nested files as delivered.
pub(crate) fn attach_pending_for_read(input: &Value, ctx: &ToolContext, output: &mut ToolOutput) {
    if nested_instructions_disabled() {
        return;
    }
    let Some(project_root) = ctx.working_dir.as_deref() else {
        return;
    };
    let Some(file_path_raw) = input.get("file_path").and_then(Value::as_str) else {
        return;
    };
    let resolved_read = ctx.resolve_path(Path::new(file_path_raw));
    let Ok(root_canon) = std::fs::canonicalize(project_root) else {
        return;
    };
    let Ok(read_canon) = std::fs::canonicalize(&resolved_read) else {
        return;
    };
    if read_canon.strip_prefix(&root_canon).is_err() {
        return;
    }
    let Some(read_parent) = read_canon.parent() else {
        return;
    };
    if read_parent == root_canon {
        // Root instructions are already in `static_part`.
        return;
    }

    // Build ancestor directory chain strictly below `root_canon`, parent -> child.
    let mut ancestor_dirs = Vec::new();
    let mut cursor = read_parent;
    while cursor != root_canon {
        ancestor_dirs.push(cursor.to_path_buf());
        let Some(parent) = cursor.parent() else {
            break;
        };
        if !parent.starts_with(&root_canon) {
            break;
        }
        cursor = parent;
    }
    ancestor_dirs.reverse();
    if ancestor_dirs.is_empty() {
        return;
    }

    let compaction_gen = exposure_store::current_compaction_generation(&ctx.session_id);
    let (root_paths, mut seen_texts) =
        crate::prompt::loaded_root_instruction_signatures(Some(&root_canon));
    let mut seen_paths: HashSet<PathBuf> = root_paths.into_iter().collect();

    let whole_read = is_whole_read_request(input);
    let mut pending_meta: Vec<Value> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    let mut total_chars = 0usize;

    for dir in ancestor_dirs {
        for rel_name in NESTED_NAMES {
            let candidate = dir.join(rel_name);
            if !candidate.is_file() {
                continue;
            }
            let Ok(cand_canon) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            if seen_paths.contains(&cand_canon) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&cand_canon) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() || seen_texts.contains(trimmed) {
                seen_paths.insert(cand_canon);
                continue;
            }

            let rel_display = cand_canon
                .strip_prefix(&root_canon)
                .unwrap_or(&cand_canon)
                .display()
                .to_string()
                .replace('\\', "/");

            // Self-read parity with Claude Code `register.ts`: do not echo the
            // instruction file being read back as an attachment; mark seen on
            // whole-file delivery.
            if cand_canon == read_canon {
                seen_paths.insert(cand_canon.clone());
                if whole_read
                    && exposure_store::try_claim_nested_instruction(
                        &ctx.session_id,
                        &cand_canon,
                        compaction_gen,
                    )
                {
                    pending_meta.push(json!({
                        "rel_path": rel_display,
                        "canonical_path": cand_canon.display().to_string(),
                        "self_read": true,
                    }));
                }
                continue;
            }

            let clipped = if trimmed.len() > MAX_NESTED_INSTRUCTION_FILE_CHARS {
                format!(
                    "{}\n... [nested instruction truncated]",
                    crate::util::truncate_str(trimmed, MAX_NESTED_INSTRUCTION_FILE_CHARS)
                )
            } else {
                trimmed.to_string()
            };

            let block = format!(
                "<nested-instructions path=\"{rel_display}\">\n{clipped}\n</nested-instructions>"
            );
            if !blocks.is_empty() && total_chars + block.len() > MAX_NESTED_INSTRUCTION_TOTAL_CHARS
            {
                continue;
            }
            if !exposure_store::try_claim_nested_instruction(
                &ctx.session_id,
                &cand_canon,
                compaction_gen,
            ) {
                seen_paths.insert(cand_canon);
                continue;
            }
            total_chars += block.len();
            seen_paths.insert(cand_canon.clone());
            seen_texts.insert(trimmed.to_string());
            blocks.push(block);
            pending_meta.push(json!({
                "rel_path": rel_display,
                "canonical_path": cand_canon.display().to_string(),
                "self_read": false,
            }));
        }
    }

    let mut footer_bytes: Option<usize> = None;
    if !blocks.is_empty() {
        let joined = blocks.join("\n\n");
        footer_bytes = Some(joined.len());
        if !output.output.is_empty() && !output.output.ends_with('\n') {
            output.output.push('\n');
        }
        output.output.push('\n');
        output.output.push_str(&joined);
    }

    if !pending_meta.is_empty() {
        let meta = output.metadata.get_or_insert_with(|| json!({}));
        if let Some(obj) = meta.as_object_mut() {
            obj.insert(PENDING_META_KEY.to_string(), Value::Array(pending_meta));
            if let Some(bytes) = footer_bytes {
                obj.insert("pending_nested_footer_bytes".to_string(), json!(bytes));
            }
        }
    }
}

/// Extract the exact trailing `<nested-instructions ...>...</nested-instructions>`
/// footer appended by [`attach_pending_for_read`] so numbered-read budget
/// truncation can preserve it within the allocated byte budget.
pub(super) fn extract_trailing_attached_blocks(output: &ToolOutput) -> Option<String> {
    let bytes = output
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("pending_nested_footer_bytes"))
        .and_then(Value::as_u64)? as usize;
    if bytes == 0 || bytes > output.output.len() {
        return None;
    }
    let start = output.output.len() - bytes;
    if !output.output.is_char_boundary(start) {
        return None;
    }
    let tail = &output.output[start..];
    if tail.starts_with("<nested-instructions path=\"") && tail.ends_with("</nested-instructions>")
    {
        Some(tail.to_string())
    } else {
        None
    }
}

fn is_withheld(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("⚠️ OUTPUT WITHHELD:") || trimmed.starts_with("⚠️ CONTEXT LIMIT REACHED:")
}

/// Confirm which pending nested instructions actually survived context-guard
/// and parallel-wave truncation and mark ONLY those as delivered (releasing
/// claims for any dropped/withheld/errored attachments).
pub(crate) fn confirm_delivered_nested_instructions(
    session_id: &str,
    output: &ToolOutput,
    is_error: bool,
    compaction_generation: usize,
) {
    if session_id.trim().is_empty() {
        return;
    }
    let Some(entries) = output
        .metadata
        .as_ref()
        .and_then(|meta| meta.get(PENDING_META_KEY))
        .and_then(Value::as_array)
    else {
        return;
    };

    let drop_all = is_error || is_withheld(&output.output);
    let read_has_more = output
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("read_range"))
        .and_then(|r| r.get("has_more"))
        .and_then(Value::as_bool);
    let batch_intact = output
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("delivered_reads"))
        .is_some();

    let mut confirmed = Vec::new();
    let mut dropped = Vec::new();
    for entry in entries {
        let Some(canon) = entry.get("canonical_path").and_then(Value::as_str) else {
            continue;
        };
        let canon_path = PathBuf::from(canon);
        if drop_all {
            dropped.push(canon_path);
            continue;
        }
        let Some(rel_path) = entry.get("rel_path").and_then(Value::as_str) else {
            dropped.push(canon_path);
            continue;
        };
        let self_read = entry
            .get("self_read")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if self_read {
            let batch_self_complete = entry.get("self_read_complete").and_then(Value::as_bool);
            let ok = match batch_self_complete {
                Some(complete) => complete && batch_intact,
                None => {
                    super::read::delivered_read_range_from_output(&output.output).is_some()
                        && read_has_more == Some(false)
                }
            };
            if ok {
                confirmed.push(canon_path);
            } else {
                dropped.push(canon_path);
            }
            continue;
        }

        let open_tag = format!("<nested-instructions path=\"{rel_path}\">");
        if let Some(start) = output.output.rfind(&open_tag) {
            let tail = &output.output[start + open_tag.len()..];
            let next_open = tail.find("<nested-instructions path=");
            let close_pos = tail.find("</nested-instructions>");
            if let Some(close) = close_pos
                && next_open.is_none_or(|next| close < next)
            {
                confirmed.push(canon_path);
            } else {
                dropped.push(canon_path);
            }
        } else {
            dropped.push(canon_path);
        }
    }

    exposure_store::settle_nested_instructions(
        session_id,
        &confirmed,
        &dropped,
        compaction_generation,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx(session_id: &str, root: &Path) -> ToolContext {
        ToolContext {
            session_id: session_id.to_string(),
            message_id: "msg_1".to_string(),
            tool_call_id: "call_1".to_string(),
            working_dir: Some(root.to_path_buf()),
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::Direct,
        }
    }

    #[test]
    fn attaches_nested_instructions_once_preserves_delivered_range_and_resets_on_compaction() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "root policy").unwrap();
        std::fs::create_dir_all(dir.path().join("pkg/sub")).unwrap();
        std::fs::write(dir.path().join("pkg/AGENTS.md"), "pkg policy").unwrap();
        std::fs::write(dir.path().join("pkg/sub/RAYU.md"), "sub rayu policy").unwrap();
        std::fs::write(dir.path().join("pkg/sub/lib.rs"), "pub fn x() {}\n").unwrap();

        let sid = format!("test-nested-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let mut out1 = ToolOutput::new("    1\tpub fn x() {}\n");
        let input = json!({"file_path": "pkg/sub/lib.rs"});
        attach_pending_for_read(&input, &ctx, &mut out1);

        // Delivered line range parser must stop cleanly before the attachment.
        assert_eq!(
            super::super::read::delivered_read_range_from_output(&out1.output),
            Some((1, 1))
        );
        let pkg_pos = out1
            .output
            .find("pkg policy")
            .expect("pkg AGENTS.md attached");
        let sub_pos = out1
            .output
            .find("sub rayu policy")
            .expect("sub RAYU.md attached");
        assert!(
            pkg_pos < sub_pos,
            "parent nested instructions precede child"
        );
        assert!(!out1.output.contains("root policy"));

        confirm_delivered_nested_instructions(&sid, &out1, false, 0);

        // Second read in the same directory does NOT re-attach already-delivered nested files.
        let mut out2 = ToolOutput::new("    1\tpub fn x() {}\n");
        attach_pending_for_read(&input, &ctx, &mut out2);
        assert!(!out2.output.contains("<nested-instructions"));

        // After compaction, nested instructions re-attach cleanly.
        exposure_store::advance_compaction(&sid, 2, 1);
        let mut out3 = ToolOutput::new("    1\tpub fn x() {}\n");
        attach_pending_for_read(&input, &ctx, &mut out3);
        assert!(out3.output.contains("pkg policy"));
        assert!(out3.output.contains("sub rayu policy"));

        exposure_store::evict_session(&sid);
    }

    #[test]
    fn truncated_output_does_not_mark_nested_instructions_delivered() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/AGENTS.md"), "important pkg rule").unwrap();
        std::fs::write(dir.path().join("pkg/a.rs"), "pub fn a() {}\n").unwrap();

        let sid = format!("test-nested-trunc-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let mut out1 = ToolOutput::new("    1\tpub fn a() {}\n");
        let input = json!({"file_path": "pkg/a.rs"});
        attach_pending_for_read(&input, &ctx, &mut out1);
        assert!(out1.output.contains("important pkg rule"));

        // Simulate wave/context truncation dropping the attachment footer.
        out1.output = "    1\tpub fn a() {}\n... [truncated]\n".to_string();
        confirm_delivered_nested_instructions(&sid, &out1, false, 0);

        // Because the attachment was dropped, the next read MUST still attach it.
        let mut out2 = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&input, &ctx, &mut out2);
        assert!(out2.output.contains("important pkg rule"));

        exposure_store::evict_session(&sid);
    }

    #[test]
    fn direct_whole_read_of_nested_agents_md_is_not_echoed_and_marks_seen() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/AGENTS.md"), "pkg direct rule\n").unwrap();
        std::fs::write(dir.path().join("pkg/a.rs"), "pub fn a() {}\n").unwrap();

        let sid = format!("test-nested-self-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let mut self_out = ToolOutput::new("    1\tpkg direct rule\n").with_metadata(
            json!({"read_range": {"start_line": 1, "end_line": 1, "has_more": false}}),
        );
        let self_in = json!({"file_path": "pkg/AGENTS.md"});
        attach_pending_for_read(&self_in, &ctx, &mut self_out);
        assert!(
            !self_out.output.contains("<nested-instructions"),
            "direct read of nested AGENTS.md must not echo itself"
        );
        confirm_delivered_nested_instructions(&sid, &self_out, false, 0);

        let mut sibling_out = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&json!({"file_path": "pkg/a.rs"}), &ctx, &mut sibling_out);
        assert!(
            !sibling_out.output.contains("<nested-instructions"),
            "sibling read after whole direct read of AGENTS.md must not re-attach it"
        );

        exposure_store::evict_session(&sid);
    }

    #[test]
    fn deduplicates_nested_instruction_identical_to_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "identical policy").unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/AGENTS.md"), "  identical policy\n").unwrap();
        std::fs::write(dir.path().join("pkg/a.rs"), "pub fn a() {}\n").unwrap();

        let sid = format!("test-nested-dedup-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let mut out = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&json!({"file_path": "pkg/a.rs"}), &ctx, &mut out);
        assert!(
            !out.output.contains("<nested-instructions"),
            "nested file duplicating root instruction text must be skipped"
        );

        exposure_store::evict_session(&sid);
    }

    #[test]
    fn parallel_reads_in_same_subdir_attach_nested_instruction_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("subpkg")).unwrap();
        std::fs::write(dir.path().join("subpkg/AGENTS.md"), "subpkg shared rule").unwrap();
        std::fs::write(dir.path().join("subpkg/a.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(dir.path().join("subpkg/b.rs"), "pub fn b() {}\n").unwrap();

        let sid = format!("test-nested-parallel-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        // Simulate two concurrent reads before either settles.
        let mut out_a = ToolOutput::new("    1\tpub fn a() {}\n");
        let mut out_b = ToolOutput::new("    1\tpub fn b() {}\n");
        attach_pending_for_read(&json!({"file_path": "subpkg/a.rs"}), &ctx, &mut out_a);
        attach_pending_for_read(&json!({"file_path": "subpkg/b.rs"}), &ctx, &mut out_b);

        assert!(out_a.output.contains("subpkg shared rule"));
        assert!(
            !out_b.output.contains("subpkg shared rule"),
            "second concurrent read must not duplicate nested instructions"
        );

        confirm_delivered_nested_instructions(&sid, &out_a, false, 0);
        confirm_delivered_nested_instructions(&sid, &out_b, false, 0);
        exposure_store::evict_session(&sid);
    }

    #[test]
    fn withheld_batch_releases_nested_claims_and_skips_batch_exposures() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("subpkg")).unwrap();
        std::fs::write(dir.path().join("subpkg/AGENTS.md"), "subpkg rule").unwrap();
        std::fs::write(dir.path().join("subpkg/a.rs"), "pub fn a() {}\n").unwrap();

        let sid = format!("test-batch-withheld-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let mut read_out = ToolOutput::new("    1\tpub fn a() {}\n");
        let input = json!({"file_path": "subpkg/a.rs"});
        attach_pending_for_read(&input, &ctx, &mut read_out);
        let sub_meta =
            exposure_store::build_batch_subcall_exposure_meta("read", &input, &read_out.output)
                .expect("subcall meta");
        let pending_nested = read_out
            .metadata
            .as_ref()
            .and_then(|m| m.get("pending_nested_instructions"))
            .cloned()
            .unwrap();

        // Simulate outer batch withheld by context overflow guard.
        let withheld_batch = ToolOutput::new("⚠️ OUTPUT WITHHELD: context limit reached")
            .with_metadata(json!({
                "batch_subcall_exposures": [sub_meta],
                "pending_nested_instructions": pending_nested,
            }));
        exposure_store::record_delivered_batch_exposures(
            &sid,
            &withheld_batch,
            Some(dir.path()),
            5,
            0,
        );
        confirm_delivered_nested_instructions(&sid, &withheld_batch, false, 0);

        let snap = exposure_store::snapshot_for_agentgrep(&sid, Some(dir.path()), || None);
        assert!(
            snap.entries.is_empty(),
            "withheld batch must not record exposures"
        );

        // Next read MUST re-attach subpkg/AGENTS.md because the withheld batch released its claim.
        let mut retry_out = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&input, &ctx, &mut retry_out);
        assert!(retry_out.output.contains("subpkg rule"));

        // Truncated (non-withheld) batch clears batch_subcall_exposures via clear_delivery_metadata.
        let mut trunc_batch =
            ToolOutput::new("--- [1] read ---\n    1\tpub fn a() {}\n\n⚠️ OUTPUT TRUNCATED")
                .with_metadata(json!({
                    "delivered_reads": [{"index": 1}],
                    "batch_subcall_exposures": [sub_meta],
                    "pending_nested_instructions": pending_nested,
                }));
        super::super::read::clear_delivery_metadata("batch", &mut trunc_batch);
        exposure_store::record_delivered_batch_exposures(
            &sid,
            &trunc_batch,
            Some(dir.path()),
            6,
            0,
        );
        confirm_delivered_nested_instructions(&sid, &trunc_batch, false, 0);
        let snap_trunc = exposure_store::snapshot_for_agentgrep(&sid, Some(dir.path()), || None);
        assert!(
            snap_trunc.entries.is_empty(),
            "truncated batch whose delivery metadata was cleared must not record exposures"
        );

        // Error delivery releases in-flight claims immediately too.
        let mut err_out = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&input, &ctx, &mut err_out);
        assert!(err_out.output.contains("subpkg rule"));
        confirm_delivered_nested_instructions(&sid, &err_out, true, 0);
        let mut after_err = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&input, &ctx, &mut after_err);
        assert!(
            after_err.output.contains("subpkg rule"),
            "errored read must release its nested-instruction claim immediately"
        );

        exposure_store::evict_session(&sid);
    }

    #[test]
    fn batch_self_read_of_nested_agents_md_confirms_only_when_batch_intact() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/AGENTS.md"), "pkg batch self rule\n").unwrap();
        std::fs::write(dir.path().join("pkg/a.rs"), "pub fn a() {}\n").unwrap();

        let sid = format!("test-batch-self-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let mut self_out = ToolOutput::new("    1\tpkg batch self rule\n").with_metadata(
            json!({"read_range": {"start_line": 1, "end_line": 1, "has_more": false}}),
        );
        attach_pending_for_read(&json!({"file_path": "pkg/AGENTS.md"}), &ctx, &mut self_out);
        let mut pending = self_out
            .metadata
            .as_ref()
            .and_then(|m| m.get("pending_nested_instructions"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap();
        for entry in &mut pending {
            entry
                .as_object_mut()
                .unwrap()
                .insert("self_read_complete".to_string(), json!(true));
        }

        let intact_batch = ToolOutput::new("--- [1] read ---\n    1\tpkg batch self rule\n")
            .with_metadata(json!({
                "delivered_reads": [{"index": 1}],
                "pending_nested_instructions": pending,
            }));
        confirm_delivered_nested_instructions(&sid, &intact_batch, false, 0);

        let mut sibling_out = ToolOutput::new("    1\tpub fn a() {}\n");
        attach_pending_for_read(&json!({"file_path": "pkg/a.rs"}), &ctx, &mut sibling_out);
        assert!(
            !sibling_out.output.contains("<nested-instructions"),
            "intact batch direct read of nested AGENTS.md must mark it delivered"
        );

        exposure_store::evict_session(&sid);
    }

    #[test]
    fn parallel_wave_budget_truncation_preserves_nested_instructions_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("subpkg")).unwrap();
        std::fs::write(
            dir.path().join("subpkg/AGENTS.md"),
            "# Subpackage Rule\nAll *_LIMIT constants must equal 64.\n",
        )
        .unwrap();

        let sid = format!("test-wave-preserve-{}", uuid::Uuid::new_v4());
        exposure_store::mark_fresh_session(&sid);
        let ctx = test_ctx(&sid, dir.path());

        let big_body: String = (1..=500)
            .map(|i| format!("{i:>5}\t// padded line content number {i:04} for budget pressure\n"))
            .collect();

        let mut outs = Vec::new();
        for name in ["alpha.rs", "beta.rs", "gamma.rs", "delta.rs"] {
            let rel = format!("subpkg/{name}");
            std::fs::write(dir.path().join(&rel), "pub const X: usize = 64;\n").unwrap();
            let mut out = ToolOutput::new(big_body.clone()).with_metadata(json!({
                "read_range": {
                    "start_line": 1,
                    "end_line": 500,
                    "has_more": true,
                    "style": "start_end",
                }
            }));
            attach_pending_for_read(&json!({"file_path": rel}), &ctx, &mut out);
            outs.push(out);
        }

        // Truncate each read to 20 KB just like apply_parallel_wave_budget(80 KB / 4).
        for out in &mut outs {
            let truncated = super::super::read::truncate_numbered_output(
                out,
                20_000,
                "truncated to fit parallel output budget",
            );
            assert!(truncated);
            assert!(
                out.output.len() <= 20_000,
                "truncated output must obey max_bytes: {}",
                out.output.len()
            );
            confirm_delivered_nested_instructions(&sid, out, false, 0);
        }

        let attached_count = outs
            .iter()
            .filter(|o| o.output.contains("All *_LIMIT constants must equal 64."))
            .count();
        assert_eq!(
            attached_count, 1,
            "nested instruction must survive parallel-wave truncation and appear exactly once"
        );
        // Verify delivered_read_range_from_output still parses cleanly.
        assert!(super::super::read::delivered_read_range_from_output(&outs[0].output).is_some());

        exposure_store::evict_session(&sid);
    }
}
