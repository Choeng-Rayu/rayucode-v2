use super::khmer_text;
use ratatui::text::Line;
pub use rayucode_tui_markdown::{
    CopyTargetKind, IncrementalMarkdownRenderer, MERMAID_PENDING_PLACEHOLDER_TEXT,
    MarkdownDebugStats, MarkdownMemoryProfile, RawCopyTarget, center_code_blocks,
    debug_memory_profile, debug_stats, debug_stats_json, encode_handterm_latex_apc,
    extract_copy_targets_from_rendered_lines, handterm_native_latex_for_hash, highlight_code_lines,
    highlight_file_lines, highlight_line, highlight_lines_slice,
    line_is_mermaid_pending_placeholder, mermaid_rendering_enabled, progress_bar, progress_line,
    recenter_structured_blocks_for_display, render_markdown, render_markdown_lazy,
    render_table_with_width, reset_debug_stats, set_center_code_blocks, thread_render_count,
    with_center_code_blocks, with_mermaid_rendering_override,
};

// Khmer letters are wider than the columns terminals count for them, so text is
// packed before it is measured.

pub fn render_markdown_with_width(text: &str, max_width: Option<usize>) -> Vec<Line<'static>> {
    rayucode_tui_markdown::render_markdown_with_width(&khmer_text::pack(text), max_width)
}

pub fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    rayucode_tui_markdown::wrap_line(khmer_text::pack_line(line), width)
}

pub fn wrap_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let lines = lines.into_iter().map(khmer_text::pack_line).collect();
    rayucode_tui_markdown::wrap_lines(lines, width)
}

fn to_markdown_diagram_mode(
    mode: crate::config::DiagramDisplayMode,
) -> rayucode_tui_markdown::DiagramDisplayMode {
    match mode {
        crate::config::DiagramDisplayMode::None => rayucode_tui_markdown::DiagramDisplayMode::None,
        crate::config::DiagramDisplayMode::Margin => {
            rayucode_tui_markdown::DiagramDisplayMode::Margin
        }
        crate::config::DiagramDisplayMode::Pinned => {
            rayucode_tui_markdown::DiagramDisplayMode::Pinned
        }
    }
}

fn from_markdown_diagram_mode(
    mode: rayucode_tui_markdown::DiagramDisplayMode,
) -> crate::config::DiagramDisplayMode {
    match mode {
        rayucode_tui_markdown::DiagramDisplayMode::None => crate::config::DiagramDisplayMode::None,
        rayucode_tui_markdown::DiagramDisplayMode::Margin => {
            crate::config::DiagramDisplayMode::Margin
        }
        rayucode_tui_markdown::DiagramDisplayMode::Pinned => {
            crate::config::DiagramDisplayMode::Pinned
        }
    }
}

fn to_markdown_spacing_mode(
    mode: crate::config::MarkdownSpacingMode,
) -> rayucode_tui_markdown::MarkdownSpacingMode {
    match mode {
        crate::config::MarkdownSpacingMode::Compact => {
            rayucode_tui_markdown::MarkdownSpacingMode::Compact
        }
        crate::config::MarkdownSpacingMode::Document => {
            rayucode_tui_markdown::MarkdownSpacingMode::Document
        }
    }
}

fn to_markdown_latex_mode(
    mode: crate::config::LatexRenderingMode,
) -> rayucode_tui_markdown::LatexRenderingMode {
    match mode {
        crate::config::LatexRenderingMode::None => rayucode_tui_markdown::LatexRenderingMode::None,
        crate::config::LatexRenderingMode::Unicode => {
            rayucode_tui_markdown::LatexRenderingMode::Unicode
        }
        crate::config::LatexRenderingMode::Image => {
            rayucode_tui_markdown::LatexRenderingMode::Image
        }
    }
}

pub fn install_rayu_markdown_hooks() {
    rayucode_tui_markdown::set_latex_log_hook(|error| {
        let message = format!("LaTeX image rendering fell back to Unicode: {error}");
        if rayucode_tui_markdown::latex_error_is_missing_toolchain(error) {
            crate::logging::info(&message);
        } else {
            crate::logging::warn(&message);
        }
    });
    rayucode_tui_markdown::set_config_snapshot_hook(|| {
        let cfg = crate::config::config();
        rayucode_tui_markdown::MarkdownConfigSnapshot {
            diagram_mode: to_markdown_diagram_mode(cfg.display.diagram_mode),
            markdown_spacing: to_markdown_spacing_mode(cfg.display.markdown_spacing),
            show_link_urls: cfg.display.show_link_urls,
            mermaid_enabled: cfg.features.mermaid,
            latex_rendering: to_markdown_latex_mode(cfg.display.latex_rendering),
        }
    });
    rayucode_tui_markdown::set_memory_snapshot_hook(|| {
        let snapshot = crate::process_memory::snapshot_with_source("client:markdown:memory");
        rayucode_tui_markdown::ProcessMemorySnapshot {
            rss_bytes: snapshot.rss_bytes,
            peak_rss_bytes: snapshot.peak_rss_bytes,
            virtual_bytes: snapshot.virtual_bytes,
        }
    });
}

pub fn set_diagram_mode_override(mode: Option<crate::config::DiagramDisplayMode>) {
    rayucode_tui_markdown::set_diagram_mode_override(mode.map(to_markdown_diagram_mode));
}

pub fn get_diagram_mode_override() -> Option<crate::config::DiagramDisplayMode> {
    rayucode_tui_markdown::get_diagram_mode_override().map(from_markdown_diagram_mode)
}

/// Run `f` with the diagram display mode pinned on the current thread only.
/// Unlike `set_diagram_mode_override`, this never mutates process-global
/// state, so concurrent renders (and parallel tests) are unaffected.
pub fn with_diagram_mode_scope<T>(
    mode: crate::config::DiagramDisplayMode,
    f: impl FnOnce() -> T,
) -> T {
    rayucode_tui_markdown::with_diagram_mode_scope(to_markdown_diagram_mode(mode), f)
}

pub fn with_deferred_mermaid_render_context<T>(f: impl FnOnce() -> T) -> T {
    rayucode_tui_markdown::with_deferred_mermaid_render_context(f)
}
