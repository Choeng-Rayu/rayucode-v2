//! File-link clicking, Right Side Panel code-viewer opening, per-tool inline
//! output/diff toggling, and `$VISUAL`/`$EDITOR` line-jump command building.

use super::super::*;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

#[path = "navigation_open_outside.rs"]
mod open_outside;

/// Build an interactive `$VISUAL`/`$EDITOR` command targeting `file_path` and,
/// for recognized editors, jumping directly to 1-based `line`.
pub(in crate::tui::app) fn build_editor_command_at_line(
    editor_raw: &str,
    file_path: &std::path::Path,
    line: Option<usize>,
) -> Result<std::process::Command, String> {
    let Some((program, mut args)) =
        super::super::commands::parse_editor_command_line(editor_raw, cfg!(windows))
    else {
        return Err(
            "$VISUAL/$EDITOR is empty or has unbalanced quotes; cannot launch editor.".to_string(),
        );
    };
    let line = line.filter(|&l| l >= 1);
    let bin = std::path::Path::new(&program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&program)
        .to_ascii_lowercase();
    let bin = bin
        .strip_suffix(".exe")
        .or_else(|| bin.strip_suffix(".cmd"))
        .or_else(|| bin.strip_suffix(".bat"))
        .unwrap_or(&bin);

    let file_str = file_path.to_string_lossy().into_owned();
    if let Some(line_num) = line {
        match bin {
            "code" | "code-insiders" | "codium" | "cursor" | "windsurf" => {
                args.push("--goto".to_string());
                args.push(format!("{file_str}:{line_num}"));
            }
            "zed" | "subl" | "sublime_text" | "idea" | "pycharm" | "rustrover" => {
                args.push(format!("{file_str}:{line_num}"));
            }
            "vim" | "nvim" | "vi" | "nano" | "emacs" | "emacsclient" | "hx" | "helix" | "less"
            | "micro" | "joe" | "kak" => {
                args.push(format!("+{line_num}"));
                args.push(file_str);
            }
            _ => {
                args.push(file_str);
            }
        }
    } else {
        args.push(file_str);
    }

    #[cfg(windows)]
    {
        crate::platform::build_interactive_command_std(&program, &args, None)
            .map_err(|error| format!("Failed to prepare editor '{}': {}", editor_raw, error))
    }
    #[cfg(not(windows))]
    {
        let mut command = std::process::Command::new(&program);
        command.args(&args);
        Ok(command)
    }
}

impl App {
    /// Toggle inline expansion for a specific tool output or inline diff block.
    pub(in crate::tui::app) fn toggle_tool_output_expand(&mut self, tool_key: &str) {
        self.rich_display_ui.toggle_tool(tool_key);
    }

    pub(super) fn resolve_workspace_path(&self, raw_path: &str) -> Option<std::path::PathBuf> {
        let decoded = crate::tui::ui_file_links::normalize_file_url_path(raw_path);
        let clean = decoded.as_ref().trim();
        let clean = clean.strip_prefix('@').unwrap_or(clean);
        let base = self
            .session
            .working_dir
            .as_deref()
            .map(std::path::PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                let Ok(dir) = std::env::current_dir() else {
                    return None;
                };
                Some(dir)
            });
        if let Some(dir) = base.as_deref() {
            let session_paths =
                crate::tui::ui_file_links::collect_session_file_paths(&self.display_messages);
            if let Some(verified) =
                crate::tui::ui_file_links::resolve_verified_file_path(dir, clean, &session_paths)
            {
                return Some(verified);
            }
        }
        if let Some(rest) = clean.strip_prefix("~/")
            && let Some(home) = dirs::home_dir()
        {
            return Some(home.join(rest));
        }
        let candidate = std::path::Path::new(clean);
        if candidate.is_absolute() {
            return Some(candidate.to_path_buf());
        }
        Some(base?.join(candidate))
    }

    pub(in crate::tui::app) fn try_open_local_file_link(&mut self, target: &str) -> bool {
        let trimmed = target.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("mailto:")
        {
            return false;
        }
        let (path_only, line_num) = crate::tui::ui_file_links::parse_file_path_with_line(trimmed);
        let path_only = path_only.split(['#', '?']).next().unwrap_or(path_only);
        if path_only.is_empty() || path_only.contains("://") {
            return false;
        }
        let Some(resolved) = self.resolve_workspace_path(path_only) else {
            return false;
        };
        if !resolved.exists() {
            return false;
        }
        self.open_file_in_side_panel(&resolved.to_string_lossy(), line_num)
    }

    /// Open a local workspace/repository file in the Right Side Panel as a
    /// syntax-highlighted code viewer (or Markdown view for `.md`/`.markdown`),
    /// optionally highlighting and scrolling to 1-based `target_line`. Folders
    /// and files that are not text open outside of Rayu.
    pub(in crate::tui::app) fn open_file_in_side_panel(
        &mut self,
        raw_path: &str,
        target_line: Option<usize>,
    ) -> bool {
        const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

        if crate::tui::is_ssh_remote() {
            self.set_status_notice("Remote file preview is unavailable over SSH");
            return true;
        }

        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let (parsed_path, parsed_line) =
            crate::tui::ui_file_links::parse_file_path_with_line(trimmed);
        let effective_line = target_line.or(parsed_line).filter(|&l| l >= 1);

        let resolved = self
            .resolve_workspace_path(parsed_path)
            .unwrap_or_else(|| std::path::PathBuf::from(parsed_path));

        let Ok(path) = resolved.canonicalize() else {
            self.set_status_notice(format!("File not found: {}", parsed_path));
            return true;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            self.set_status_notice(format!("Failed to read file metadata: {}", parsed_path));
            return true;
        };
        if meta.is_dir() {
            return self.open_outside(&path);
        }
        if !meta.is_file() {
            self.set_status_notice(format!("Not a regular file: {}", parsed_path));
            return true;
        }
        if open_outside::has_viewer(&path) || meta.len() > MAX_PREVIEW_BYTES {
            return self.open_outside(&path);
        }

        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.set_status_notice(format!("Failed to read file: {}", error));
                return true;
            }
        };
        let probe_len = bytes.len().min(8192);
        if bytes[..probe_len].contains(&0) {
            return self.open_outside(&path);
        }

        let content = String::from_utf8_lossy(&bytes).into_owned();
        let title = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(parsed_path)
            .to_string();

        let is_markdown = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            });

        let id = if is_markdown {
            format!("linked-markdown:{}", path.display())
        } else {
            format!("linked-code:{}", path.display())
        };

        let page = crate::side_panel::SidePanelPage {
            id: id.clone(),
            title: title.clone(),
            file_path: path.to_string_lossy().into_owned(),
            format: crate::side_panel::SidePanelPageFormat::Markdown,
            pdf_data: None,
            source: crate::side_panel::SidePanelPageSource::LinkedFile,
            content,
            updated_at_ms: 0,
        };
        let preview_content = page.content.clone();

        self.rich_display_ui
            .set_highlight_line(id.clone(), effective_line);

        let mut snapshot = self.side_panel.clone();
        if let Some(existing) = snapshot.pages.iter_mut().find(|existing| existing.id == id) {
            *existing = page;
        } else {
            snapshot.pages.push(page);
        }
        snapshot.focused_page_id = Some(id);
        self.side_panel_user_hidden = false;
        self.transcript_view = None;
        self.apply_side_panel_snapshot(snapshot);

        // Apply target-line scroll AFTER `apply_side_panel_snapshot`, which
        // resets `diff_pane_scroll = 0` when the focused page changes.
        if let Some(line) = effective_line {
            let layout = crate::tui::ui::last_layout_snapshot();
            let viewport_h = layout
                .and_then(|l| l.diff_pane_area)
                .map(|r| r.height.saturating_sub(1) as usize)
                .or_else(|| layout.map(|l| l.messages_area.height as usize))
                .unwrap_or(24)
                .max(3);
            let target_visual = if is_markdown {
                line.saturating_sub(1)
            } else {
                let scrollbar_cols =
                    usize::from(crate::tui::TuiState::side_panel_native_scrollbar(self));
                let predicted_pane_w = layout
                    .and_then(|l| l.diff_pane_area)
                    .map(|r| r.width)
                    .or_else(|| {
                        layout.and_then(|l| {
                            if crate::tui::TuiState::side_panel_fullscreen(self) {
                                Some(l.messages_area.width)
                            } else {
                                crate::tui::ui::compute_side_pane_width(
                                    l.messages_area.width,
                                    self.diagram_pane_ratio,
                                )
                            }
                        })
                    })
                    .unwrap_or(40);
                let inner_w = (predicted_pane_w as usize)
                    .saturating_sub(1 + scrollbar_cols)
                    .max(12);
                crate::tui::ui::linked_code_visual_row_for_line(&preview_content, inner_w, line)
            };
            self.diff_pane_scroll = target_visual.saturating_sub(viewport_h / 3);
            self.diff_pane_auto_scroll = false;
        } else {
            self.diff_pane_scroll = 0;
            self.diff_pane_auto_scroll = false;
        }

        self.set_diff_pane_focus(true);
        self.set_status_notice(match effective_line {
            Some(line) => format!("Opened {}:{}", title, line),
            None => format!("Opened {}", title),
        });
        true
    }

    /// Launch `$VISUAL`/`$EDITOR` for the focused Right Side Panel file page
    /// (jumping to the highlighted `:line` when available).
    pub(in crate::tui::app) fn open_focused_side_panel_in_editor(&mut self) -> bool {
        if crate::tui::is_ssh_remote() {
            self.set_status_notice("External editor launch is unavailable over SSH");
            return true;
        }
        let Some((page_id, file_path)) = self
            .side_panel
            .focused_page()
            .filter(|p| !p.file_path.trim().is_empty())
            .map(|p| (p.id.clone(), p.file_path.clone()))
        else {
            return false;
        };
        let path = std::path::Path::new(&file_path);
        if !path.exists() {
            self.set_status_notice(format!("File does not exist on disk: {}", file_path));
            return true;
        }
        let target_line = self.rich_display_ui.highlight_line(&page_id);
        let editor = super::super::commands::default_visual_or_editor();
        let mut command = match build_editor_command_at_line(&editor, path, target_line) {
            Ok(cmd) => cmd,
            Err(error) => {
                self.set_status_notice(error);
                return true;
            }
        };
        match super::super::commands::run_interactive_editor(&mut command) {
            Ok(status) if status.success() => {
                self.refresh_linked_side_panel_page(&page_id, path);
                self.force_full_redraw = true;
                self.set_status_notice(format!("Closed editor for {}", file_path));
            }
            Ok(status) => {
                self.refresh_linked_side_panel_page(&page_id, path);
                self.force_full_redraw = true;
                self.set_status_notice(format!(
                    "Editor '{}' exited with status {}",
                    editor, status
                ));
            }
            Err(error) => {
                self.force_full_redraw = true;
                self.set_status_notice(format!("Failed to launch editor '{}': {}", editor, error));
            }
        }
        true
    }

    fn refresh_linked_side_panel_page(&mut self, page_id: &str, path: &std::path::Path) {
        const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if !meta.is_file() || meta.len() > MAX_PREVIEW_BYTES {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        if bytes[..bytes.len().min(8192)].contains(&0) {
            return;
        }
        let saved_scroll = self.diff_pane_scroll;
        let saved_auto_scroll = self.diff_pane_auto_scroll;
        let mut snapshot = self.side_panel.clone();
        if let Some(page) = snapshot.pages.iter_mut().find(|p| {
            p.id == page_id && p.source == crate::side_panel::SidePanelPageSource::LinkedFile
        }) {
            page.content = String::from_utf8_lossy(&bytes).into_owned();
            self.apply_side_panel_snapshot(snapshot);
            self.diff_pane_scroll = saved_scroll;
            self.diff_pane_auto_scroll = saved_auto_scroll;
        }
    }

    pub(super) fn try_handle_side_panel_editor_click(
        &mut self,
        mouse: MouseEvent,
        layout: crate::tui::ui::LayoutSnapshot,
    ) -> bool {
        if self.side_panel.focused_page().is_some()
            && !crate::tui::TuiState::swarm_panel_full_page(self)
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && layout
                .diff_pane_area
                .and_then(crate::tui::ui::side_panel_open_editor_area)
                .is_some_and(|area| {
                    crate::tui::layout_utils::point_in_rect(mouse.column, mouse.row, area)
                })
            && self
                .side_panel
                .focused_page()
                .is_some_and(|p| !p.file_path.trim().is_empty())
            && !crate::tui::is_ssh_remote()
        {
            self.open_focused_side_panel_in_editor();
            return true;
        }
        false
    }

    pub(super) fn try_handle_rich_chat_click(
        &mut self,
        mouse: MouseEvent,
        question_active: bool,
    ) -> Option<&'static str> {
        if question_active || !matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
            return None;
        }
        if let Some(tool_key) =
            crate::tui::ui::tool_toggle_target_from_screen(mouse.column, mouse.row)
        {
            self.toggle_tool_output_expand(&tool_key);
            return Some("toggle_tool_output_expand");
        }
        if let Some((path, line_num)) =
            crate::tui::ui::file_link_target_from_screen(mouse.column, mouse.row)
            && self.open_file_in_side_panel(&path, line_num)
        {
            return Some("open_file_link");
        }
        None
    }

    pub(in crate::tui::app) fn try_open_repository_markdown_link(&mut self, target: &str) -> bool {
        if crate::tui::is_ssh_remote() {
            return false;
        }
        let path_target = target.split(['#', '?']).next().unwrap_or(target);
        let decoded = crate::tui::ui_file_links::normalize_file_url_path(path_target);
        let path_target = decoded.as_ref();
        let relative = std::path::Path::new(path_target);
        if relative.is_absolute()
            || path_target.contains("://")
            || !relative
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            return false;
        }

        let repository = self
            .session
            .working_dir
            .as_deref()
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let Ok(dir) = std::env::current_dir() else {
                    return None;
                };
                Some(dir)
            });
        let Some(repository) = repository.and_then(|path| {
            let root = crate::tui::ui_file_links::find_git_root_cached(&path).unwrap_or(path);
            let Ok(canon) = root.canonicalize() else {
                return None;
            };
            Some(canon)
        }) else {
            return false;
        };
        // Looked up like a path in plain text: in the project, its repository, and
        // the projects inside it.
        let Some(Ok(path)) = self
            .resolve_workspace_path(path_target)
            .map(|path| path.canonicalize())
        else {
            self.set_status_notice(format!("Markdown file not found: {}", path_target));
            return true;
        };
        if !path.starts_with(&repository) {
            self.set_status_notice("Refused to open a Markdown file outside the repository");
            return true;
        }

        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => {
                self.set_status_notice(format!("Failed to read Markdown file: {}", error));
                return true;
            }
        };
        let title = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(path_target)
            .to_string();
        let id = format!("linked-markdown:{}", path.display());
        let page = crate::side_panel::SidePanelPage {
            id: id.clone(),
            title: title.clone(),
            file_path: path.to_string_lossy().into_owned(),
            format: crate::side_panel::SidePanelPageFormat::Markdown,
            pdf_data: None,
            source: crate::side_panel::SidePanelPageSource::LinkedFile,
            content,
            updated_at_ms: 0,
        };

        let mut snapshot = self.side_panel.clone();
        if let Some(existing) = snapshot.pages.iter_mut().find(|existing| existing.id == id) {
            *existing = page;
        } else {
            snapshot.pages.push(page);
        }
        snapshot.focused_page_id = Some(id);
        self.side_panel_user_hidden = false;
        self.transcript_view = None;
        self.apply_side_panel_snapshot(snapshot);
        self.set_diff_pane_focus(true);
        self.set_status_notice(format!("Opened Markdown: {}", title));
        true
    }
}
