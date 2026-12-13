#[path = "navigation_diagram_fit.rs"]
mod diagram_fit;
use super::*;
use crate::tui::ui::input_ui;
use ratatui::layout::Rect;

#[path = "panel_controls.rs"]
mod panel_controls;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MouseScrollTraceState {
    chat_offset: usize,
    auto_scroll_paused: bool,
    mouse_queue: i16,
    mouse_target: Option<MouseScrollTarget>,
    diff_offset: usize,
    diff_auto_scroll: bool,
    diagram_focus: bool,
    diagram_x: i32,
    diagram_y: i32,
    diagram_zoom: u8,
    help_scroll: Option<usize>,
    changelog_scroll: Option<usize>,
}

impl MouseScrollTraceState {
    fn capture(app: &App) -> Self {
        Self {
            chat_offset: app.scroll_offset,
            auto_scroll_paused: app.auto_scroll_paused,
            mouse_queue: app.mouse_scroll_queue,
            mouse_target: app.mouse_scroll_target,
            diff_offset: app.diff_pane_scroll,
            diff_auto_scroll: app.diff_pane_auto_scroll,
            diagram_focus: app.diagram_focus,
            diagram_x: app.diagram_scroll_x,
            diagram_y: app.diagram_scroll_y,
            diagram_zoom: app.diagram_zoom,
            help_scroll: app.help_scroll,
            changelog_scroll: app.changelog_scroll,
        }
    }

    fn summary(&self) -> String {
        format!(
            "chat={} auto={} queue={} target={:?} diff={} diff_auto={} diagram_focus={} diagram=({},{} @ {}%) help={:?} changelog={:?}",
            self.chat_offset,
            self.auto_scroll_paused,
            self.mouse_queue,
            self.mouse_target,
            self.diff_offset,
            self.diff_auto_scroll,
            self.diagram_focus,
            self.diagram_x,
            self.diagram_y,
            self.diagram_zoom,
            self.help_scroll,
            self.changelog_scroll,
        )
    }
}

fn tui_mouse_scroll_trace_enabled() -> bool {
    std::env::var_os("RAYU_TUI_SCROLL_TRACE").is_some()
}

fn is_mouse_scroll_kind(kind: MouseEventKind) -> bool {
    matches!(
        kind,
        MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight
    )
}

impl App {
    /// Default rows moved per raw SGR mouse-wheel event (1 row, matching Claude Code
    /// and native terminal expectations since modern emulators/trackpads emit one
    /// event per intended row or 3 events per discrete wheel notch).
    const MOUSE_SCROLL_INTENT_LINES: i16 = 1;
    /// Upper bound on lines enqueued per wheel event after sustained rapid flicks.
    const MOUSE_SCROLL_MAX_INTENT_LINES: i16 = 3;
    /// Maximum accumulated scroll momentum so motion stops cleanly when scrolling ends.
    const MOUSE_SCROLL_MAX_QUEUE: i16 = 12;
    /// Inter-event gap window (ms) within which consecutive same-direction wheel events
    /// gently ramp scroll speed; slower events reset immediately to the base step.
    const MOUSE_SCROLL_ACCEL_WINDOW_MS: u128 = 40;
    /// Linear ramp per rapid event (+0.25 rows/event): a 3-event mouse detent stays at
    /// 1+1+1 = 3 rows total while a sustained trackpad flick smoothly ramps 1 -> 2 -> 3.
    const MOUSE_SCROLL_ACCEL_STEP: f32 = 0.25;

    fn log_mouse_scroll_trace(
        &self,
        mouse: MouseEvent,
        decision: &str,
        scroll_only: bool,
        before: Option<&MouseScrollTraceState>,
    ) {
        let after = MouseScrollTraceState::capture(self);
        let before_summary = before
            .map(MouseScrollTraceState::summary)
            .unwrap_or_else(|| "unrecorded".to_string());
        let changed = before.is_some_and(|before| before != &after);
        let layout = super::super::ui::last_layout_snapshot();
        let over_messages = layout.as_ref().is_some_and(|layout| {
            super::super::layout_utils::point_in_rect(mouse.column, mouse.row, layout.messages_area)
        });
        let over_diagram = layout
            .as_ref()
            .and_then(|layout| layout.diagram_area)
            .is_some_and(|area| {
                super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
            });
        let over_diff = layout
            .as_ref()
            .and_then(|layout| layout.diff_pane_area)
            .is_some_and(|area| {
                super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
            });

        crate::logging::event_info(
            "TUI_MOUSE_SCROLL",
            [
                ("kind", format!("{:?}", mouse.kind)),
                ("column", mouse.column.to_string()),
                ("row", mouse.row.to_string()),
                ("modifiers", format!("{:?}", mouse.modifiers)),
                ("decision", decision.to_string()),
                ("scroll_only", scroll_only.to_string()),
                ("changed", changed.to_string()),
                ("over_messages", over_messages.to_string()),
                ("over_diagram", over_diagram.to_string()),
                ("over_diff", over_diff.to_string()),
                (
                    "side_panel_visible",
                    self.side_panel.focused_page().is_some().to_string(),
                ),
                ("before", before_summary),
                ("after", after.summary()),
            ],
        );
    }

    /// If a left-click landed on an inline image's `expand` badge or on the
    /// rendered image itself, cycle that image's size and return `true`.
    /// Returns `false` (so the click can fall through to link/selection
    /// handling) when neither was hit.
    pub(super) fn try_cycle_image_expand_at(&mut self, column: u16, row: u16) -> bool {
        let centered = self.centered;
        let Some(image_id) = super::super::ui::inline_image_expand_target_from_screen(column, row)
            .or_else(|| {
                super::super::ui::inline_image_body_target_from_screen(column, row, centered)
            })
        else {
            return false;
        };
        // A collapsed tool-image label is also a show action. Honor it even
        // when the global image visibility preference was previously off.
        if !self.inline_images_visible {
            self.inline_images_visible = true;
            super::ui_prefs::save_inline_images_visible(true);
        }
        let level = self.cycle_image_expand(image_id);
        let size = match level {
            crate::tui::ui::inline_image_ui::ImageExpandLevel::Fit => "fit",
            crate::tui::ui::inline_image_ui::ImageExpandLevel::Large => "large",
            crate::tui::ui::inline_image_ui::ImageExpandLevel::Full => "full",
        };
        crate::tui::mermaid::set_mermaid_inline_expand_level(image_id, level as u8);
        if let Some(source) = crate::tui::mermaid::mermaid_source_for_hash(image_id) {
            let copied = super::helpers::copy_to_clipboard(&source);
            self.set_status_notice(if copied {
                format!("Image size: {size} · Mermaid code copied")
            } else {
                format!("Image size: {size} · Could not copy Mermaid code")
            });
        } else if let Some((media_type, data)) =
            super::super::ui::inline_image_ui::payload_for_copy(image_id)
        {
            let copied = super::helpers::copy_image_to_clipboard(&media_type, &data);
            self.set_status_notice(if copied {
                format!("Image size: {size} · Image copied")
            } else {
                format!("Image size: {size} · Could not copy image")
            });
        }
        true
    }

    /// Ctrl+wheel (also how terminals report a trackpad pinch) over an inline
    /// image steps its size one level without wrapping. Returns `false` when
    /// the pointer is not over an image so the wheel scrolls the chat instead.
    pub(super) fn try_zoom_inline_image_at(
        &mut self,
        column: u16,
        row: u16,
        direction: i8,
    ) -> bool {
        use crate::tui::ui::inline_image_ui::ImageExpandLevel;
        let centered = self.centered;
        let Some(image_id) =
            super::super::ui::inline_image_body_target_from_screen(column, row, centered)
                .or_else(|| super::super::ui::inline_image_expand_target_from_screen(column, row))
        else {
            return false;
        };
        let current = self
            .expanded_images
            .get(&image_id)
            .copied()
            .unwrap_or_default();
        let next =
            ImageExpandLevel::from_index(crate::tui::mermaid::step_distinct_mermaid_inline_level(
                image_id,
                current as u8,
                direction,
            ));
        if next == current {
            return true;
        }
        if matches!(next, ImageExpandLevel::Fit) {
            self.expanded_images.remove(&image_id);
        } else {
            self.expanded_images.insert(image_id, next);
        }
        self.expanded_images_version = self.expanded_images_version.wrapping_add(1);
        crate::tui::mermaid::set_mermaid_inline_expand_level(image_id, next as u8);
        self.set_status_notice(match next {
            ImageExpandLevel::Fit => "Image size: fit",
            ImageExpandLevel::Large => "Image size: large",
            ImageExpandLevel::Full => "Image size: full",
        });
        true
    }

    /// If a left-click landed on a swarm notification's `▸ expand` /
    /// `▾ collapse` badge, toggle that notification between its tldr line and
    /// its full body. Returns `false` when the click was elsewhere.
    pub(super) fn try_toggle_swarm_expand_at(&mut self, column: u16, row: u16) -> bool {
        let Some(msg_idx) = super::super::ui::swarm_expand_target_from_screen(column, row) else {
            return false;
        };
        self.toggle_swarm_message_expand(msg_idx)
    }

    /// Toggle the collapsed/expanded state of the swarm notification at
    /// transcript index `msg_idx`. Returns `true` when the message was a
    /// collapsible swarm card and its state changed.
    pub(super) fn toggle_swarm_message_expand(&mut self, msg_idx: usize) -> bool {
        let Some(message) = self.display_messages.get(msg_idx) else {
            return false;
        };
        let oauth = message.role == "system" && message.title.as_deref() == Some("OpenAI login");
        if message.role != "swarm" && !oauth {
            return false;
        }
        let normalized = rayucode_tui_messages::collapse_long_swarm_content(&message.content);
        let Some(toggled) = rayucode_tui_messages::toggle_collapsible_swarm_content(&normalized)
        else {
            return false;
        };
        let expanded = rayucode_tui_messages::parse_collapsible_swarm_content(&toggled)
            .map(|parsed| parsed.expanded)
            .unwrap_or(false);
        if !self.replace_display_message_content(msg_idx, toggled) {
            return false;
        }
        self.set_status_notice(if oauth && expanded {
            "Login details expanded"
        } else if oauth {
            "Login details collapsed"
        } else if expanded {
            "Swarm message expanded"
        } else {
            "Swarm message collapsed"
        });
        true
    }

    pub(super) fn try_open_link_at(&mut self, column: u16, row: u16) -> bool {
        if let Some(index) = super::super::ui::oauth_login_link_message_from_screen(column, row)
            && let Some(message) = self.display_messages.get(index)
            && message.role == "system"
            && message.title.as_deref() == Some("OpenAI login")
            && let Some(parsed) =
                rayucode_tui_messages::parse_collapsible_swarm_content(&message.content)
            && let Some(url) = parsed.body.lines().find_map(|line| {
                line.strip_prefix("[Open OpenAI sign-in](")?
                    .strip_suffix(')')
            })
        {
            let url = url.to_string();
            let opened = Self::open_auth_browser(&url);
            self.set_status_notice(if opened {
                "Sign-in browser launch requested"
            } else {
                "Could not open browser. Expand details to copy the URL."
            });
            return true;
        }
        let Some(target) = super::super::ui::link_target_from_screen_with_state(column, row, self)
        else {
            return false;
        };

        if self.try_open_repository_markdown_link(&target) {
            return true;
        }

        if self.try_open_local_file_link(&target) {
            return true;
        }

        match super::helpers::open_path_or_url_detached(&target) {
            Ok(()) => self.set_status_notice(format!("Opened link: {}", target)),
            Err(e) => self.set_status_notice(format!("Failed to open link: {}", e)),
        }
        true
    }

    /// Toggle inline expansion for a specific tool output or inline diff block.
    pub(super) fn toggle_tool_output_expand(&mut self, tool_key: &str) {
        if !self.expanded_tool_ids.remove(tool_key) {
            self.expanded_tool_ids.insert(tool_key.to_string());
        }
        self.expanded_tool_outputs_version = self.expanded_tool_outputs_version.wrapping_add(1);
    }

    fn resolve_workspace_path(&self, raw_path: &str) -> Option<std::path::PathBuf> {
        let candidate = std::path::Path::new(raw_path);
        if candidate.is_absolute() {
            return Some(candidate.to_path_buf());
        }
        let base = self
            .session
            .working_dir
            .as_deref()
            .map(std::path::PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| std::env::current_dir().ok())?;
        Some(base.join(candidate))
    }

    fn try_open_local_file_link(&mut self, target: &str) -> bool {
        let trimmed = target.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("mailto:")
        {
            return false;
        }
        let stripped = trimmed.strip_prefix("file://").unwrap_or(trimmed);
        let (path_only, line_num) = crate::tui::ui_file_links::parse_file_path_with_line(stripped);
        let path_only = path_only.split(['#', '?']).next().unwrap_or(path_only);
        if path_only.contains("://") {
            return false;
        }
        let Some(resolved) = self.resolve_workspace_path(path_only) else {
            return false;
        };
        if !resolved.is_file() {
            return false;
        }
        self.open_file_in_side_panel(path_only, line_num)
    }

    /// Open a local workspace/repository file in the Right Side Panel as a
    /// syntax-highlighted code viewer (or Markdown view for `.md`/`.markdown`),
    /// optionally highlighting and scrolling to 1-based `target_line`.
    pub(super) fn open_file_in_side_panel(
        &mut self,
        raw_path: &str,
        target_line: Option<usize>,
    ) -> bool {
        const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

        if crate::tui::is_ssh_remote() {
            self.set_status_notice("Remote file preview is unavailable over SSH");
            return true;
        }

        let trimmed = raw_path
            .trim()
            .strip_prefix("file://")
            .unwrap_or(raw_path.trim());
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
            self.set_status_notice(format!("Path is a directory: {}", parsed_path));
            return true;
        }
        if !meta.is_file() {
            self.set_status_notice(format!("Not a regular file: {}", parsed_path));
            return true;
        }
        if meta.len() > MAX_PREVIEW_BYTES {
            self.set_status_notice(format!(
                "File too large for side-panel preview (> 2 MiB): {}",
                parsed_path
            ));
            return true;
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
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(parsed_path);
            self.set_status_notice(format!("Binary file cannot be previewed as text: {}", name));
            return true;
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

        if let Some(line) = effective_line {
            self.side_panel_highlight_lines.insert(id.clone(), line);
        } else {
            self.side_panel_highlight_lines.remove(&id);
        }

        let mut snapshot = self.side_panel.clone();
        if let Some(existing) = snapshot.pages.iter_mut().find(|existing| existing.id == id) {
            *existing = page;
        } else {
            snapshot.pages.push(page);
        }
        snapshot.focused_page_id = Some(id);
        self.side_panel_user_hidden = false;
        self.apply_side_panel_snapshot(snapshot);

        // Apply target-line scroll AFTER `apply_side_panel_snapshot`, which
        // resets `diff_pane_scroll = 0` when the focused page changes.
        if let Some(line) = effective_line {
            let layout = super::super::ui::last_layout_snapshot();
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
                                super::super::ui::compute_side_pane_width(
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
                super::super::ui::linked_code_visual_row_for_line(&preview_content, inner_w, line)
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
    pub(super) fn open_focused_side_panel_in_editor(&mut self) -> bool {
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
        let target_line = self.side_panel_highlight_lines.get(&page_id).copied();
        let editor = super::commands::default_visual_or_editor();
        let mut command =
            match super::commands::build_editor_command_at_line(&editor, path, target_line) {
                Ok(cmd) => cmd,
                Err(error) => {
                    self.set_status_notice(error);
                    return true;
                }
            };
        match super::commands::run_interactive_editor(&mut command) {
            Ok(status) if status.success() => {
                // Reload the previewed file from disk so edits made in `$EDITOR`
                // show up immediately without losing the user's scroll position.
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

    pub(super) fn try_open_repository_markdown_link(&mut self, target: &str) -> bool {
        if crate::tui::is_ssh_remote() {
            return false;
        }
        let path_target = target.split(['#', '?']).next().unwrap_or(target);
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
            .or_else(|| std::env::current_dir().ok());
        let Some(repository) = repository.and_then(|path| path.canonicalize().ok()) else {
            return false;
        };
        let Ok(path) = repository.join(relative).canonicalize() else {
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
        self.apply_side_panel_snapshot(snapshot);
        self.set_diff_pane_focus(true);
        self.set_status_notice(format!("Opened Markdown: {}", title));
        true
    }

    #[cfg(test)]
    pub(super) fn try_open_link_at_with<F, E>(
        &mut self,
        column: u16,
        row: u16,
        mut open_url: F,
    ) -> bool
    where
        F: FnMut(&str) -> Result<(), E>,
        E: std::fmt::Display,
    {
        let Some(url) = super::super::ui::link_target_from_screen_with_state(column, row, self)
        else {
            return false;
        };

        match open_url(&url) {
            Ok(()) => self.set_status_notice(format!("Opened link: {}", url)),
            Err(e) => self.set_status_notice(format!("Failed to open link: {}", e)),
        }
        true
    }

    pub(super) fn scroll_max_estimate(&self) -> usize {
        let renderer_max = super::super::ui::last_max_scroll();
        let Some(layout) = super::super::ui::last_layout_snapshot() else {
            return renderer_max.max(
                self.display_messages
                    .len()
                    .saturating_mul(100)
                    .saturating_add(self.streaming.streaming_text.len()),
            );
        };

        // In the steady state the renderer has already computed the exact scroll
        // extent from the prepared/cached transcript. Avoid re-walking and
        // measuring every message on each scroll input, which is noticeable in
        // very long sessions. The estimate below is only needed while streaming
        // can make LAST_MAX_SCROLL stale between frames.
        if renderer_max > 0 && !self.is_processing && self.streaming.streaming_text.is_empty() {
            return renderer_max;
        }

        // While streaming, input can arrive after new text has been appended but before the next
        // full frame recomputes LAST_MAX_SCROLL.  Using only the stale rendered max makes the first
        // scroll-up convert from bottom-follow mode to an absolute offset that is too close to the
        // top, so the viewport appears to jump/shift as the transcript grows.  Keep the renderer's
        // exact value when available, but never let the estimate fall behind the current transcript.
        let width = layout.messages_area.width.max(1) as usize;
        let viewport = layout.messages_area.height as usize;
        let estimated_lines = self.estimated_chat_wrapped_lines(width);
        let estimated_max = estimated_lines.saturating_sub(viewport);
        renderer_max.max(estimated_max)
    }

    fn estimated_chat_wrapped_lines(&self, width: usize) -> usize {
        use unicode_width::UnicodeWidthStr;

        fn wrapped_text_lines(text: &str, width: usize) -> usize {
            if text.is_empty() {
                return 0;
            }
            text.lines()
                .map(|line| UnicodeWidthStr::width(line).max(1).div_ceil(width))
                .sum::<usize>()
                .max(1)
        }

        // Summing wrapped lines across the whole transcript on every scroll input
        // is O(messages) and noticeable on long sessions while streaming (when the
        // renderer's exact LAST_MAX_SCROLL can be momentarily stale). The history
        // portion only changes when `display_messages_version` changes, so memoize
        // it per (version, width) and add only the live streaming delta each call.
        thread_local! {
            static MESSAGE_LINES_CACHE: std::cell::Cell<Option<(u64, usize, usize)>> =
                const { std::cell::Cell::new(None) };
        }

        let message_lines = MESSAGE_LINES_CACHE.with(|cache| {
            if let Some((version, cached_width, lines)) = cache.get()
                && version == self.display_messages_version
                && cached_width == width
            {
                return lines;
            }
            let lines = self
                .display_messages
                .iter()
                .map(|message| wrapped_text_lines(&message.content, width))
                .sum::<usize>();
            cache.set(Some((self.display_messages_version, width, lines)));
            lines
        });

        message_lines.saturating_add(wrapped_text_lines(&self.streaming.streaming_text, width))
    }

    pub(super) fn diagram_available(&self) -> bool {
        self.diagram_mode == crate::config::DiagramDisplayMode::Pinned
            && self.diagram_pane_enabled
            && !crate::tui::mermaid::get_active_diagrams().is_empty()
    }

    pub(super) fn normalize_diagram_state(&mut self) {
        if self.diagram_mode != crate::config::DiagramDisplayMode::Pinned {
            self.diagram_focus = false;
            self.diagram_index = 0;
            self.diagram_scroll_x = 0;
            self.diagram_scroll_y = 0;
            self.last_visible_diagram_hash = None;
            return;
        }
        if !self.diagram_pane_enabled {
            self.diagram_focus = false;
        }

        let diagram_count = crate::tui::mermaid::get_active_diagrams().len();
        if diagram_count == 0 {
            self.diagram_focus = false;
            self.diagram_index = 0;
            self.diagram_scroll_x = 0;
            self.diagram_scroll_y = 0;
            self.last_visible_diagram_hash = None;
            return;
        }

        if self.diagram_index >= diagram_count {
            self.diagram_index = 0;
            self.diagram_scroll_x = 0;
            self.diagram_scroll_y = 0;
        }

        self.last_visible_diagram_hash = self.current_visible_diagram_hash();
    }

    pub(super) fn set_diagram_focus(&mut self, focus: bool) {
        if self.diagram_focus == focus {
            return;
        }
        self.diagram_focus = focus;
        self.diff_pane_focus = false;
        if focus {
            self.set_status_notice("Focus: diagram (hjkl pan, [/] zoom, +/- resize)");
        } else {
            self.set_status_notice("Focus: chat");
        }
    }

    /// Mirrors the renderer: a File diff pane is only drawn once an edit exists.
    pub(super) fn diff_pane_visible(&self) -> bool {
        !crate::tui::TuiState::swarm_panel_full_page(self)
            && (self.side_panel.focused_page().is_some()
                || (self.diff_mode.is_file() && self.display_edit_tool_message_count > 0))
    }

    pub(super) fn set_diff_pane_focus(&mut self, focus: bool) {
        if self.diff_pane_focus == focus {
            return;
        }
        self.diff_pane_focus = focus;
        self.diagram_focus = false;
        if focus {
            if self.side_panel.focused_page_id.as_deref()
                == Some(super::split_view::SPLIT_VIEW_PAGE_ID)
            {
                self.set_status_notice(
                    "Focus: split view (j/k scroll, Esc to return, Ctrl+H back to chat)",
                );
            } else if self.side_panel.focused_page().is_some() {
                self.set_status_notice(
                    "Focus: side pane (j/k scroll, h/l pan diagrams, Esc to return)",
                );
            } else {
                self.set_status_notice("Focus: side pane (j/k scroll, Esc to return)");
            }
        } else {
            self.set_status_notice("Focus: chat");
        }
    }

    pub(super) fn pan_diff_pane_x(&mut self, dx: i32) {
        self.diff_pane_scroll_x = self
            .diff_pane_scroll_x
            .saturating_add(dx)
            .clamp(-4096, 4096);
    }

    pub(super) fn close_panel_image_preview(&mut self) {
        self.panel_image_preview = None;
        crate::tui::mermaid::clear_image_state();
    }

    pub(super) fn adjust_side_panel_image_zoom(&mut self, delta_percent: i16) {
        let current = self.side_panel_image_zoom_percent as i16;
        let next = current.saturating_add(delta_percent).clamp(25, 250) as u8;
        if next == self.side_panel_image_zoom_percent {
            return;
        }
        self.side_panel_image_zoom_percent = next;
        self.diff_pane_scroll_x = 0;
        crate::tui::clear_side_panel_render_caches();
        crate::tui::mermaid::clear_image_state();
        self.set_status_notice(format!("Side image zoom: {}%", next));
    }

    pub(super) fn reset_side_panel_image_zoom(&mut self) {
        if self.side_panel_image_zoom_percent == 100 {
            return;
        }
        self.side_panel_image_zoom_percent = 100;
        self.diff_pane_scroll_x = 0;
        crate::tui::clear_side_panel_render_caches();
        crate::tui::mermaid::clear_image_state();
        self.set_status_notice("Side image zoom: fit".to_string());
    }

    pub(super) fn handle_diff_pane_focus_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if !self.diff_pane_focus || modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }

        let line_amount = self.side_pane_line_scroll_amount();
        let page_amount = self.side_pane_page_scroll_amount();

        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.side_pane_scroll_by(line_amount as isize);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.side_pane_scroll_by(-(line_amount as isize));
            }
            KeyCode::Char('d') | KeyCode::PageDown => {
                self.side_pane_scroll_by(page_amount as isize);
            }
            KeyCode::Char('u') | KeyCode::PageUp => {
                self.side_pane_scroll_by(-(page_amount as isize));
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.diff_pane_scroll = 0;
                self.diff_pane_auto_scroll = false;
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.diff_pane_scroll = usize::MAX;
                self.diff_pane_auto_scroll = true;
            }
            KeyCode::Tab if self.side_panel.focused_page().is_some() => {
                self.focus_adjacent_side_panel_page(1);
            }
            KeyCode::BackTab if self.side_panel.focused_page().is_some() => {
                self.focus_adjacent_side_panel_page(-1);
            }
            KeyCode::Char('h') | KeyCode::Left if self.side_panel.focused_page().is_some() => {
                self.pan_diff_pane_x(-4);
            }
            KeyCode::Char('l') | KeyCode::Right if self.side_panel.focused_page().is_some() => {
                self.pan_diff_pane_x(4);
            }
            KeyCode::Char('+') | KeyCode::Char('=') if self.side_panel.focused_page().is_some() => {
                self.adjust_side_panel_image_zoom(10);
            }
            KeyCode::Char('-') if self.side_panel.focused_page().is_some() => {
                self.adjust_side_panel_image_zoom(-10);
            }
            KeyCode::Char('0') if self.side_panel.focused_page().is_some() => {
                self.reset_side_panel_image_zoom();
            }
            KeyCode::Char('o')
                if self
                    .side_panel
                    .focused_page()
                    .is_some_and(|p| !p.file_path.trim().is_empty()) =>
            {
                self.open_focused_side_panel_in_editor();
            }
            KeyCode::Esc => {
                self.set_diff_pane_focus(false);
            }
            _ => {}
        }

        true
    }

    fn focus_adjacent_side_panel_page(&mut self, delta: isize) {
        let page_count = self.side_panel.pages.len();
        if page_count < 2 {
            return;
        }

        let current_index = self
            .side_panel
            .focused_page_id
            .as_deref()
            .and_then(|focused_id| {
                self.side_panel
                    .pages
                    .iter()
                    .position(|page| page.id == focused_id)
            })
            .unwrap_or(0);
        let next_index = (current_index as isize + delta).rem_euclid(page_count as isize) as usize;

        let next_id = self.side_panel.pages[next_index].id.clone();
        self.side_panel.focused_page_id = Some(next_id.clone());
        self.last_side_panel_focus_id = Some(next_id);
        self.diff_pane_scroll = 0;
        self.diff_pane_auto_scroll = true;
        crate::tui::clear_side_panel_render_caches();
    }

    pub(super) fn side_pane_has_visual_images(&self) -> bool {
        if self.side_panel_user_hidden {
            return false;
        }
        self.side_pane_has_visual_images_ignoring_user_hidden()
    }

    pub(super) fn side_pane_has_visual_images_ignoring_user_hidden(&self) -> bool {
        // Images now render inline in the transcript flow, not in the side
        // panel, so they no longer drive the side-panel visibility heuristics.
        false
    }

    pub(super) fn update_pinned_images_auto_hide(&mut self) -> bool {
        // Images render inline in the transcript now, so there is no longer a
        // pinned-image side panel to auto-reveal or auto-hide.
        self.pinned_images_auto_hide_deadline = None;
        self.pinned_images_seen_count = 0;
        false
    }

    fn side_pane_line_scroll_amount(&self) -> usize {
        if self.side_pane_has_visual_images() {
            1
        } else {
            3
        }
    }

    fn side_pane_page_scroll_amount(&self) -> usize {
        if self.side_pane_has_visual_images() {
            8
        } else {
            20
        }
    }

    /// Scroll the shared right side pane by `delta` lines (negative = up).
    ///
    /// All side-pane scroll paths (keyboard, mouse wheel, native scrollbar)
    /// funnel through here so they share the same semantics:
    /// - a stored `usize::MAX` (follow-bottom) offset is first resolved to the
    ///   renderer's last effective scroll so relative motion works from the
    ///   position actually on screen, and
    /// - downward motion clamps to the renderer's last known max scroll so the
    ///   offset cannot accumulate invisible "phantom" overscroll that would
    ///   have to be unwound before upward scrolling moves the view again.
    ///
    /// Returns `true` if the stored offset changed.
    pub(super) fn side_pane_scroll_by(&mut self, delta: isize) -> bool {
        let rendered_max = super::super::ui::last_diff_pane_max_scroll();
        // A rendered frame exists when the pane reported any content lines,
        // even if everything fits (max scroll 0).
        let has_rendered_frame =
            rendered_max > 0 || super::super::ui::pinned_pane_total_lines() > 0;
        let stored = self.diff_pane_scroll;
        let mut current = if stored == usize::MAX {
            super::super::ui::last_diff_pane_effective_scroll()
        } else {
            stored
        };
        if has_rendered_frame {
            // Drop any phantom offset beyond the rendered extent (content may
            // have shrunk since the offset was stored) so motion is applied to
            // the position actually on screen.
            current = current.min(rendered_max);
        }
        let next = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else if has_rendered_frame {
            current
                .saturating_add(delta.unsigned_abs())
                .min(rendered_max)
        } else {
            // No frame rendered yet: allow the motion and let the renderer
            // clamp on the next draw.
            current.saturating_add(delta.unsigned_abs())
        };
        self.diff_pane_scroll = next;
        self.diff_pane_auto_scroll = false;
        stored != next
    }

    pub(crate) fn configured_mouse_scroll_base() -> i16 {
        std::env::var("RAYU_SCROLL_SPEED")
            .ok()
            .and_then(|v| v.trim().parse::<i16>().ok())
            .map(|n| n.clamp(1, 6))
            .unwrap_or(Self::MOUSE_SCROLL_INTENT_LINES)
    }

    pub(super) fn enqueue_mouse_scroll(&mut self, target: MouseScrollTarget, direction: i16) {
        if direction == 0 {
            return;
        }
        let dir = direction.signum();

        let trace_scroll = tui_mouse_scroll_trace_enabled();
        let before_queue = self.mouse_scroll_queue;
        let before_target = self.mouse_scroll_target;
        let queue_target_changed = self.mouse_scroll_target != Some(target);
        let accel_target_changed = self
            .last_mouse_scroll_target
            .is_some_and(|prev| prev != target);
        let reversed = self.mouse_scroll_direction != 0 && self.mouse_scroll_direction != dir;
        if queue_target_changed || reversed {
            self.mouse_scroll_target = Some(target);
            self.mouse_scroll_queue = 0;
        }

        // Gentle linear ramp matching Claude Code's native terminal scroll feel:
        // deliberate clicks and slow trackpad swipes stay at `base` (1 row/event);
        // sustained rapid flicks (<= 40ms gap) ramp +0.25/event up to the cap so a
        // 3-event wheel notch stays 1+1+1 = 3 rows while long flicks glide smoothly.
        let now = Instant::now();
        let gap = self
            .last_mouse_scroll
            .map(|last| now.saturating_duration_since(last));
        self.last_mouse_scroll = Some(now);
        self.last_mouse_scroll_target = Some(target);
        self.mouse_scroll_direction = dir;

        let base = Self::configured_mouse_scroll_base();
        let (next_accel, intent) = Self::next_mouse_scroll_intent(
            self.mouse_scroll_accel,
            base,
            gap,
            accel_target_changed || reversed,
        );
        self.mouse_scroll_accel = next_accel;

        let delta = dir * intent;
        self.mouse_scroll_queue = self
            .mouse_scroll_queue
            .saturating_add(delta)
            .clamp(-Self::MOUSE_SCROLL_MAX_QUEUE, Self::MOUSE_SCROLL_MAX_QUEUE);
        if trace_scroll {
            crate::logging::event_info(
                "TUI_MOUSE_SCROLL_QUEUE",
                [
                    ("target", format!("{:?}", target)),
                    ("direction", dir.to_string()),
                    ("delta", delta.to_string()),
                    ("accel", format!("{:.2}", self.mouse_scroll_accel)),
                    ("before_queue", before_queue.to_string()),
                    ("before_target", format!("{:?}", before_target)),
                    ("after_queue", self.mouse_scroll_queue.to_string()),
                    ("after_target", format!("{:?}", self.mouse_scroll_target)),
                ],
            );
        }
        self.drain_mouse_scroll_animation(base as usize);
    }

    /// Queue an exact row delta supplied by a native terminal integration.
    ///
    /// Unlike a terminal mouse notch, the native host has already converted its
    /// pixel gesture into rows, so applying extra acceleration would amplify the
    /// gesture. Commit one row immediately for responsive feedback and let
    /// subsequent redraw ticks reveal the remaining intermediate rows.
    pub(super) fn enqueue_native_scroll(&mut self, target: MouseScrollTarget, delta: i32) {
        if delta == 0 {
            return;
        }

        if self.mouse_scroll_target != Some(target) {
            self.mouse_scroll_target = Some(target);
            self.mouse_scroll_queue = 0;
        }

        let delta = delta.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        self.mouse_scroll_queue = self
            .mouse_scroll_queue
            .saturating_add(delta)
            .clamp(-Self::MOUSE_SCROLL_MAX_QUEUE, Self::MOUSE_SCROLL_MAX_QUEUE);
        self.drain_mouse_scroll_animation(1);
    }

    /// Advance the mouse-scroll velocity ramp for one event, returning
    /// `(updated_accel, rows_for_this_event)`.
    pub(super) fn next_mouse_scroll_intent(
        current_accel: f32,
        base: i16,
        gap: Option<std::time::Duration>,
        reset: bool,
    ) -> (f32, i16) {
        let base_f = base.max(1) as f32;
        let cap_f = Self::MOUSE_SCROLL_MAX_INTENT_LINES.max(base.saturating_mul(2)) as f32;
        let within_window =
            !reset && gap.is_some_and(|d| d.as_millis() <= Self::MOUSE_SCROLL_ACCEL_WINDOW_MS);
        let next = if within_window {
            (current_accel.max(base_f) + Self::MOUSE_SCROLL_ACCEL_STEP).min(cap_f)
        } else {
            base_f
        };
        (next, (next.floor() as i16).max(base.max(1)))
    }

    pub(super) fn mouse_scroll_drain_amount(&self) -> usize {
        // Gentle ease-out: drain at most 2 lines per frame on a burst,
        // decelerating to 1 line as the queue empties so scrolling stops cleanly.
        let queued = self.mouse_scroll_queue.unsigned_abs() as usize;
        if queued >= 4 { 2 } else { 1 }
    }

    fn drain_mouse_scroll_animation(&mut self, max_steps: usize) {
        let Some(target) = self.mouse_scroll_target else {
            self.mouse_scroll_queue = 0;
            return;
        };
        if self.mouse_scroll_queue == 0 || max_steps == 0 {
            if self.mouse_scroll_queue == 0 {
                self.mouse_scroll_target = None;
            }
            return;
        }

        let direction = self.mouse_scroll_queue.signum();
        let steps = max_steps.min(self.mouse_scroll_queue.unsigned_abs() as usize);
        let before_queue = self.mouse_scroll_queue;
        let before = tui_mouse_scroll_trace_enabled().then(|| MouseScrollTraceState::capture(self));

        for _ in 0..steps {
            if !self.apply_mouse_scroll_step(target, direction) {
                self.mouse_scroll_queue = 0;
                self.mouse_scroll_target = None;
                if let Some(before) = before.as_ref() {
                    crate::logging::event_info(
                        "TUI_MOUSE_SCROLL_DRAIN",
                        [
                            ("target", format!("{:?}", target)),
                            ("direction", direction.to_string()),
                            ("steps", steps.to_string()),
                            ("before_queue", before_queue.to_string()),
                            ("after_queue", self.mouse_scroll_queue.to_string()),
                            ("stopped_early", "true".to_string()),
                            ("before", before.summary()),
                            ("after", MouseScrollTraceState::capture(self).summary()),
                        ],
                    );
                }
                return;
            }
        }

        self.mouse_scroll_queue -= direction * steps as i16;
        if self.mouse_scroll_queue == 0 {
            self.mouse_scroll_target = None;
        }
        if let Some(before) = before.as_ref() {
            crate::logging::event_info(
                "TUI_MOUSE_SCROLL_DRAIN",
                [
                    ("target", format!("{:?}", target)),
                    ("direction", direction.to_string()),
                    ("steps", steps.to_string()),
                    ("before_queue", before_queue.to_string()),
                    ("after_queue", self.mouse_scroll_queue.to_string()),
                    ("stopped_early", "false".to_string()),
                    ("before", before.summary()),
                    ("after", MouseScrollTraceState::capture(self).summary()),
                ],
            );
        }
    }

    pub(super) fn apply_mouse_scroll_step(
        &mut self,
        target: MouseScrollTarget,
        direction: i16,
    ) -> bool {
        match target {
            MouseScrollTarget::Chat => {
                if direction < 0 {
                    self.scroll_up(1)
                } else {
                    self.scroll_down(1)
                }
            }
            MouseScrollTarget::SidePane => {
                self.side_pane_scroll_by(if direction < 0 { -1 } else { 1 })
            }
            MouseScrollTarget::HelpOverlay => {
                let Some(current) = self.help_scroll else {
                    return false;
                };
                self.help_scroll = Some(if direction < 0 {
                    current.saturating_sub(1)
                } else {
                    current.saturating_add(1)
                });
                true
            }
            MouseScrollTarget::ChangelogOverlay => {
                let Some(current) = self.changelog_scroll else {
                    return false;
                };
                self.changelog_scroll = Some(if direction < 0 {
                    current.saturating_sub(1)
                } else {
                    current.saturating_add(1)
                });
                true
            }
            MouseScrollTarget::PopMessagesOverlay => self.scroll_pop_messages_overlay_by(direction),
            MouseScrollTarget::CommitLogOverlay => self.scroll_commit_log_overlay(direction),
            MouseScrollTarget::FileReviewOverlay => self.scroll_file_review_overlay(direction),
            MouseScrollTarget::ModelStatusOverlay => {
                let Some(current) = self.model_status_scroll else {
                    return false;
                };
                self.model_status_scroll = Some(if direction < 0 {
                    current.saturating_sub(1)
                } else {
                    current.saturating_add(1)
                });
                true
            }
            MouseScrollTarget::SessionPickerPreview => {
                let Some(picker_cell) = self.session_picker_overlay.as_ref() else {
                    return false;
                };
                picker_cell
                    .borrow_mut()
                    .apply_preview_scroll_step(direction)
            }
        }
    }

    pub(super) fn progress_mouse_scroll_animation(&mut self) {
        self.drain_mouse_scroll_animation(self.mouse_scroll_drain_amount());
    }

    pub(super) fn cycle_diagram(&mut self, direction: i32) {
        let diagrams = crate::tui::mermaid::get_active_diagrams();
        let count = diagrams.len();
        if count == 0 {
            return;
        }
        let current = self.diagram_index.min(count - 1);
        let next = if direction < 0 {
            if current == 0 { count - 1 } else { current - 1 }
        } else if current + 1 >= count {
            0
        } else {
            current + 1
        };
        self.diagram_index = next;
        self.reset_diagram_view_to_fit();
        self.last_visible_diagram_hash = diagrams.get(next).map(|diagram| diagram.hash);
        self.set_status_notice(format!("Diagram {}/{}", next + 1, count));
    }

    pub(super) fn pan_diagram(&mut self, dx: i32, dy: i32) {
        self.diagram_scroll_x = (self.diagram_scroll_x + dx).max(0);
        self.diagram_scroll_y = (self.diagram_scroll_y + dy).max(0);
    }

    pub(super) const DIAGRAM_PANE_ANIM_DURATION: f32 = 0.15;

    fn diagram_pane_ratio_limits(&self) -> (u8, u8) {
        match self.diagram_pane_position {
            crate::config::DiagramPanePosition::Side => (25, 100),
            crate::config::DiagramPanePosition::Top => (20, 100),
        }
    }

    fn set_diagram_pane_ratio(&mut self, next: i16, animate: bool, announce: bool) {
        let (min_ratio, max_ratio) = self.diagram_pane_ratio_limits();
        let next = next.clamp(min_ratio as i16, max_ratio as i16) as u8;
        let current_target = self.diagram_pane_ratio_target;
        if next == current_target {
            if !animate {
                self.diagram_pane_ratio = next;
                self.diagram_pane_ratio_from = next;
                self.diagram_pane_anim_start = None;
            }
            return;
        }

        if animate {
            self.diagram_pane_ratio_from = self.animated_diagram_pane_ratio();
            self.diagram_pane_ratio_target = next;
            self.diagram_pane_anim_start = Some(Instant::now());
        } else {
            self.diagram_pane_ratio = next;
            self.diagram_pane_ratio_from = next;
            self.diagram_pane_ratio_target = next;
            self.diagram_pane_anim_start = None;
        }

        self.handle_diagram_geometry_change();

        if announce {
            self.set_status_notice(format!("Diagram pane: {}%", next));
        }
    }

    pub(super) fn animated_diagram_pane_ratio(&self) -> u8 {
        let Some(start) = self.diagram_pane_anim_start else {
            return self.diagram_pane_ratio_target;
        };
        let elapsed = start.elapsed().as_secs_f32();
        let t = (elapsed / Self::DIAGRAM_PANE_ANIM_DURATION).clamp(0.0, 1.0);
        let t = t * t * (3.0 - 2.0 * t);
        let from = self.diagram_pane_ratio_from as f32;
        let to = self.diagram_pane_ratio_target as f32;
        (from + (to - from) * t).round() as u8
    }

    pub(super) fn adjust_diagram_pane_ratio(&mut self, delta: i8) {
        let next = self.diagram_pane_ratio_target as i16 + delta as i16;
        self.diagram_pane_ratio_user_adjusted = true;
        self.set_diagram_pane_ratio(next, true, true);
    }

    pub(super) fn set_diagram_pane_ratio_immediate(&mut self, next: u8) {
        self.diagram_pane_ratio_user_adjusted = true;
        self.set_diagram_pane_ratio(next as i16, false, false);
    }

    pub(super) fn set_side_panel_ratio_preset(&mut self, next: u8) {
        self.set_diagram_pane_ratio(next as i16, false, false);
        self.set_status_notice(format!("Side panel: {}%", self.diagram_pane_ratio_target));
    }

    /// Toggle whether inline transcript images render expanded or as
    /// collapsed label stubs. Persisted so the choice survives restarts and
    /// session resumes.
    pub(super) fn toggle_inline_images(&mut self) {
        self.inline_images_visible = !self.inline_images_visible;
        super::ui_prefs::save_inline_images_visible(self.inline_images_visible);
        self.set_status_notice(if self.inline_images_visible {
            "Inline images: ON".to_string()
        } else {
            let alt = rayucode_tui_core::keybind::alt_chord("Shift+I");
            format!("Inline images: hidden ({alt} to show)")
        });
    }

    /// Toggle the per-image inline expand level (Fit <-> Large) for
    /// `image_id`. Bumps `expanded_images_version` so the body/full-prep
    /// caches rebuild with the new placeholder geometry. Returns the new level.
    pub(super) fn cycle_image_expand(
        &mut self,
        image_id: u64,
    ) -> crate::tui::ui::inline_image_ui::ImageExpandLevel {
        use crate::tui::ui::inline_image_ui::ImageExpandLevel;
        let current = self
            .expanded_images
            .get(&image_id)
            .copied()
            .unwrap_or_default();
        let mut next = ImageExpandLevel::from_index(
            crate::tui::mermaid::next_distinct_mermaid_inline_level(image_id, current as u8),
        );
        // Fit is also the default collapsed state for tool images. Even a
        // width-bound image with identical size caps must be able to open.
        if current == ImageExpandLevel::Fit && next == ImageExpandLevel::Fit {
            next = ImageExpandLevel::Large;
        }
        if matches!(next, ImageExpandLevel::Fit) {
            self.expanded_images.remove(&image_id);
        } else {
            self.expanded_images.insert(image_id, next);
        }
        self.expanded_images_version = self.expanded_images_version.wrapping_add(1);
        let status = match next {
            ImageExpandLevel::Fit => "Image size: fit",
            ImageExpandLevel::Large => "Image size: large",
            ImageExpandLevel::Full => "Image size: full",
        };
        self.set_status_notice(status);
        next
    }

    pub(super) fn adjust_diagram_zoom(&mut self, delta: i8) {
        let next = (self.diagram_zoom as i16 + delta as i16).clamp(50, 200) as u8;
        if next != self.diagram_zoom {
            self.diagram_zoom = next;
            self.set_status_notice(format!("Diagram zoom: {}%", next));
        }
    }

    pub(super) fn toggle_diagram_pane(&mut self) {
        if self.diagram_mode != crate::config::DiagramDisplayMode::Pinned {
            self.diagram_mode = crate::config::DiagramDisplayMode::Pinned;
        }
        super::super::markdown::set_diagram_mode_override(Some(self.diagram_mode));
        self.diagram_pane_enabled = !self.diagram_pane_enabled;
        if !self.diagram_pane_enabled {
            self.diagram_focus = false;
        }
        let status = if self.diagram_pane_enabled {
            "Diagram pane: ON"
        } else {
            "Diagram pane: OFF"
        };
        self.set_status_notice(status);
    }

    pub(super) fn toggle_diagram_pane_position(&mut self) {
        use crate::config::DiagramPanePosition;
        self.diagram_pane_position = match self.diagram_pane_position {
            DiagramPanePosition::Side => DiagramPanePosition::Top,
            DiagramPanePosition::Top => DiagramPanePosition::Side,
        };
        let (min_ratio, max_ratio) = self.diagram_pane_ratio_limits();
        self.diagram_pane_ratio_target = self.diagram_pane_ratio_target.clamp(min_ratio, max_ratio);
        self.diagram_pane_ratio = self.diagram_pane_ratio_target;
        self.diagram_pane_ratio_from = self.diagram_pane_ratio_target;
        self.diagram_pane_anim_start = None;
        self.handle_diagram_geometry_change();
        let label = match self.diagram_pane_position {
            DiagramPanePosition::Side => "side",
            DiagramPanePosition::Top => "top",
        };
        self.set_status_notice(format!("Diagram pane: {}", label));
    }

    pub(super) fn pop_out_diagram(&mut self) {
        let diagrams = super::super::mermaid::get_active_diagrams();
        let total = diagrams.len();
        if total == 0 {
            self.set_status_notice("No diagrams to open");
            return;
        }
        let index = self.diagram_index.min(total - 1);
        let diagram = &diagrams[index];
        if let Some(path) = super::super::mermaid::get_cached_path(diagram.hash) {
            if path.exists() {
                match super::helpers::open_path_or_url_detached(&path) {
                    Ok(_) => self.set_status_notice(format!(
                        "Opened diagram {}/{} in viewer",
                        index + 1,
                        total
                    )),
                    Err(e) => self.set_status_notice(format!("Failed to open: {}", e)),
                }
            } else {
                self.set_status_notice("Diagram image not found on disk");
            }
        } else {
            self.set_status_notice("Diagram not cached");
        }
    }

    pub(super) fn handle_diagram_ctrl_key(
        &mut self,
        code: KeyCode,
        diagram_available: bool,
    ) -> bool {
        if diagram_available {
            match code {
                KeyCode::Left => {
                    if !self.diagram_focus {
                        return false;
                    }
                    self.cycle_diagram(-1);
                    return true;
                }
                KeyCode::Right => {
                    if !self.diagram_focus {
                        return false;
                    }
                    self.cycle_diagram(1);
                    return true;
                }
                KeyCode::Char('h') => {
                    if !self.diagram_focus {
                        return false;
                    }
                    self.set_diagram_focus(false);
                    return true;
                }
                KeyCode::Char('l') => {
                    self.set_diagram_focus(true);
                    return true;
                }
                _ => {}
            }
        }
        if self.diff_pane_visible() {
            match code {
                KeyCode::Char('l') => {
                    self.set_diff_pane_focus(true);
                    return true;
                }
                KeyCode::Char('h') => {
                    self.set_diff_pane_focus(false);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    pub(super) fn ctrl_prompt_rank(code: &KeyCode, modifiers: KeyModifiers) -> Option<usize> {
        if !modifiers.contains(KeyModifiers::CONTROL)
            || modifiers.contains(KeyModifiers::ALT)
            || modifiers.contains(KeyModifiers::SHIFT)
        {
            return None;
        }
        match code {
            KeyCode::Char(c) if ('5'..='9').contains(c) => Some((*c as u8 - b'0') as usize),
            _ => None,
        }
    }

    pub(super) fn ctrl_side_panel_ratio_preset(
        code: &KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<u8> {
        if !modifiers.contains(KeyModifiers::CONTROL)
            || modifiers.contains(KeyModifiers::ALT)
            || modifiers.contains(KeyModifiers::SHIFT)
        {
            return None;
        }
        match code {
            KeyCode::Char('1') => Some(25),
            KeyCode::Char('2') => Some(50),
            KeyCode::Char('3') => Some(75),
            KeyCode::Char('4') => Some(100),
            _ => None,
        }
    }

    pub(super) fn handle_diagram_focus_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
        diagram_available: bool,
    ) -> bool {
        if !diagram_available || !self.diagram_focus || modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }

        match code {
            KeyCode::Char('h') | KeyCode::Left => self.pan_diagram(-4, 0),
            KeyCode::Char('l') | KeyCode::Right => self.pan_diagram(4, 0),
            KeyCode::Char('k') | KeyCode::Up => self.pan_diagram(0, -3),
            KeyCode::Char('j') | KeyCode::Down => self.pan_diagram(0, 3),
            KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_diagram_pane_ratio(5),
            KeyCode::Char('-') | KeyCode::Char('_') => self.adjust_diagram_pane_ratio(-5),
            KeyCode::Char(']') => self.adjust_diagram_zoom(10),
            KeyCode::Char('[') => self.adjust_diagram_zoom(-10),
            KeyCode::Char('o') => self.pop_out_diagram(),
            KeyCode::Esc => {
                self.set_diagram_focus(false);
            }
            _ => {}
        }

        true
    }

    /// Returns true if this was a scroll-only event (safe to defer redraw during streaming)
    pub(super) fn handle_mouse_event(&mut self, mouse: MouseEvent) -> bool {
        let trace_scroll = tui_mouse_scroll_trace_enabled() && is_mouse_scroll_kind(mouse.kind);
        let trace_before = trace_scroll.then(|| MouseScrollTraceState::capture(self));
        macro_rules! finish_mouse_event {
            ($scroll_only:expr, $decision:expr) => {{
                let scroll_only = $scroll_only;
                if trace_scroll {
                    self.log_mouse_scroll_trace(
                        mouse,
                        $decision,
                        scroll_only,
                        trace_before.as_ref(),
                    );
                }
                return scroll_only;
            }};
        }

        if self
            .question_dialog
            .as_mut()
            .is_some_and(|dialog| dialog.mouse(mouse))
        {
            finish_mouse_event!(false, "question_panel");
        }

        // An active permission, question, or model-access modal hides full-screen overlays and replaces the composer.
        let question_active = self.permission_dialog.is_some()
            || self.question_dialog.is_some()
            || self.model_access_dialog.is_some();
        if !question_active && self.panel_image_preview.is_some() {
            if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
                self.close_panel_image_preview();
            }
            finish_mouse_event!(false, "panel_image_preview");
        }

        if !question_active && self.file_review_overlay.is_some() {
            let scroll_only = self.handle_file_review_overlay_mouse(mouse);
            finish_mouse_event!(scroll_only, "file_review_overlay");
        }

        if !question_active && self.activity_dashboard.open {
            let scroll_only = self.handle_activity_dashboard_mouse(mouse);
            finish_mouse_event!(scroll_only, "activity_dashboard");
        }

        if !question_active && self.commit_log_overlay.is_some() {
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::CommitLogOverlay, -1);
                    finish_mouse_event!(true, "commit_log_overlay_scroll_up");
                }
                MouseEventKind::ScrollDown => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::CommitLogOverlay, 1);
                    finish_mouse_event!(true, "commit_log_overlay_scroll_down");
                }
                _ => finish_mouse_event!(false, "commit_log_overlay_non_scroll"),
            }
        }

        if !question_active && self.pop_messages.is_overlay_open() {
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::PopMessagesOverlay, -1);
                    finish_mouse_event!(true, "pop_messages_overlay_scroll_up");
                }
                MouseEventKind::ScrollDown => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::PopMessagesOverlay, 1);
                    finish_mouse_event!(true, "pop_messages_overlay_scroll_down");
                }
                _ => finish_mouse_event!(false, "pop_messages_overlay_non_scroll"),
            }
        }

        if !question_active && self.changelog_scroll.is_some() {
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::ChangelogOverlay, -1);
                    finish_mouse_event!(true, "changelog_overlay_scroll_up");
                }
                MouseEventKind::ScrollDown => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::ChangelogOverlay, 1);
                    finish_mouse_event!(true, "changelog_overlay_scroll_down");
                }
                _ => {
                    // Let the shared copy-selection machinery handle press/drag/
                    // release so text in the overlay can be selected and copied,
                    // just like the chat viewport. Mouse capture otherwise blocks
                    // native terminal selection here.
                    if let Some(scroll_only) = self.handle_copy_selection_mouse(mouse) {
                        finish_mouse_event!(scroll_only, "changelog_overlay_copy_selection");
                    }
                    finish_mouse_event!(false, "changelog_overlay_non_scroll");
                }
            }
        }

        if !question_active && self.help_scroll.is_some() {
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::HelpOverlay, -1);
                    finish_mouse_event!(true, "help_overlay_scroll_up");
                }
                MouseEventKind::ScrollDown => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::HelpOverlay, 1);
                    finish_mouse_event!(true, "help_overlay_scroll_down");
                }
                _ => finish_mouse_event!(false, "help_overlay_non_scroll"),
            }
        }

        if !question_active && self.model_status_scroll.is_some() {
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::ModelStatusOverlay, -1);
                    finish_mouse_event!(true, "model_status_overlay_scroll_up");
                }
                MouseEventKind::ScrollDown => {
                    self.enqueue_mouse_scroll(MouseScrollTarget::ModelStatusOverlay, 1);
                    finish_mouse_event!(true, "model_status_overlay_scroll_down");
                }
                _ => finish_mouse_event!(false, "model_status_overlay_non_scroll"),
            }
        }

        if !question_active && let Some(ref picker_cell) = self.session_picker_overlay {
            // Route wheel events over the preview pane through the shared
            // scroll-momentum queue so the picker scrolls with the same smooth
            // easing as the main chat viewport. List-pane wheels step the
            // (discrete) selection immediately; other mouse events are ignored.
            let direction = match mouse.kind {
                MouseEventKind::ScrollUp => Some(-1i16),
                MouseEventKind::ScrollDown => Some(1i16),
                _ => None,
            };
            if let Some(direction) = direction {
                let (over_preview, over_list) = {
                    let picker = picker_cell.borrow();
                    (
                        picker.mouse_over_preview(mouse.column, mouse.row),
                        picker.mouse_over_list(mouse.column, mouse.row),
                    )
                };
                if over_preview {
                    self.enqueue_mouse_scroll(MouseScrollTarget::SessionPickerPreview, direction);
                    finish_mouse_event!(true, "session_picker_preview_scroll");
                } else if over_list {
                    picker_cell.borrow_mut().step_list_selection(direction);
                    finish_mouse_event!(false, "session_picker_list_step");
                }
            }
            finish_mouse_event!(false, "session_picker_overlay");
        }
        if !question_active && let Some(ref picker_cell) = self.login_picker_overlay {
            picker_cell.borrow_mut().handle_overlay_mouse(mouse);
            finish_mouse_event!(false, "login_picker_overlay");
        }
        if !question_active && let Some(ref picker_cell) = self.account_picker_overlay {
            picker_cell.borrow_mut().handle_overlay_mouse(mouse);
            finish_mouse_event!(false, "account_picker_overlay");
        }
        if !question_active && let Some(view) = crate::tui::TuiState::transcript_view(self) {
            let editing = view.editing.is_some();
            if self.copy_selection_mode
                && let Some(scroll_only) = self.handle_copy_selection_mouse(mouse)
            {
                finish_mouse_event!(scroll_only, "transcript_copy_selection");
            }
            if !editing {
                if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
                    && (self.try_cycle_image_expand_at(mouse.column, mouse.row)
                        || self.try_toggle_swarm_expand_at(mouse.column, mouse.row)
                        || self.try_open_link_at(mouse.column, mouse.row))
                {
                    finish_mouse_event!(false, "transcript_detail_click");
                }
                if mouse.modifiers.contains(KeyModifiers::CONTROL)
                    && let Some(direction) = match mouse.kind {
                        MouseEventKind::ScrollUp => Some(1),
                        MouseEventKind::ScrollDown => Some(-1),
                        _ => None,
                    }
                    && self.try_zoom_inline_image_at(mouse.column, mouse.row, direction)
                {
                    finish_mouse_event!(false, "transcript_image_zoom");
                }
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        self.scroll_up(Self::configured_mouse_scroll_base() as usize);
                    }
                    MouseEventKind::ScrollDown => {
                        self.pause_chat_auto_scroll();
                        self.scroll_down(Self::configured_mouse_scroll_base() as usize);
                    }
                    _ => {}
                }
            }
            finish_mouse_event!(is_mouse_scroll_kind(mouse.kind), "transcript_view");
        }
        if !question_active && crate::tui::TuiState::theme_picker_selected(self).is_some() {
            finish_mouse_event!(false, "theme_picker");
        }
        if self.auto_scroll_paused
            && (question_active || !self.presentation_modal_blocked())
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && super::super::ui::jump_to_latest_area().is_some_and(|area| {
                super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
            })
        {
            self.follow_chat_bottom();
            self.request_full_repaint();
            finish_mouse_event!(false, "jump_to_latest");
        }
        self.normalize_diagram_state();
        let diagram_available = self.diagram_available();
        let layout = super::super::ui::last_layout_snapshot();
        let mut over_diagram = false;
        let mut over_diff_pane = false;
        let mut on_diagram_border = false;
        let mut input_area: Option<Rect> = None;
        let mut current_messages_area: Option<Rect> = None;
        let mut current_diagram_area: Option<Rect> = None;
        let mut terminal_width: u16 = 0;
        let mut terminal_height: u16 = 0;
        if let Some(layout) = layout {
            if crate::tui::TuiState::status_notice(self).as_deref()
                == Some(super::super::ui::SIDE_PANEL_DISMISSED_HINT)
                && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                && super::super::ui::side_panel_restore_area().is_some_and(|area| {
                    super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
                })
            {
                self.toggle_side_panel();
                finish_mouse_event!(false, "side_panel_restore");
            }
            if self.side_panel.focused_page().is_some()
                && !crate::tui::TuiState::swarm_panel_full_page(self)
                && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                && layout
                    .diff_pane_area
                    .and_then(super::super::ui::side_panel_open_editor_area)
                    .is_some_and(|area| {
                        super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
                    })
                && self
                    .side_panel
                    .focused_page()
                    .is_some_and(|p| !p.file_path.trim().is_empty())
                && !crate::tui::is_ssh_remote()
            {
                self.open_focused_side_panel_in_editor();
                finish_mouse_event!(false, "side_panel_open_editor");
            }
            if self.side_panel.focused_page().is_some()
                && !crate::tui::TuiState::swarm_panel_full_page(self)
                && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                && layout
                    .diff_pane_area
                    .and_then(super::super::ui::side_panel_dismiss_area)
                    .is_some_and(|area| {
                        super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
                    })
            {
                self.dismiss_side_panel();
                finish_mouse_event!(false, "side_panel_dismiss");
            }
            current_messages_area = Some(layout.messages_area);
            current_diagram_area = layout.diagram_area;
            input_area = (!question_active).then_some(layout.input_area).flatten();
            terminal_width =
                layout.messages_area.width + layout.diagram_area.map(|a| a.width).unwrap_or(0);
            terminal_height =
                layout.messages_area.height + layout.diagram_area.map(|a| a.height).unwrap_or(0);
            if let Some(diagram_area) = layout.diagram_area {
                over_diagram = super::super::layout_utils::point_in_rect(
                    mouse.column,
                    mouse.row,
                    diagram_area,
                );
                let is_side = matches!(
                    self.diagram_pane_position,
                    crate::config::DiagramPanePosition::Side
                );
                if is_side {
                    let border_x = diagram_area.x;
                    on_diagram_border = mouse.column >= border_x.saturating_sub(1)
                        && mouse.column <= border_x.saturating_add(1);
                } else {
                    let border_y = diagram_area.y.saturating_add(diagram_area.height);
                    on_diagram_border = mouse.row >= border_y.saturating_sub(1)
                        && mouse.row <= border_y.saturating_add(1);
                }
            }
            if let Some(diff_area) = layout.diff_pane_area {
                over_diff_pane =
                    super::super::layout_utils::point_in_rect(mouse.column, mouse.row, diff_area);
            }
            if diagram_available && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                if on_diagram_border {
                    self.diagram_pane_dragging = true;
                } else if over_diagram {
                    self.set_diagram_focus(true);
                } else {
                    self.set_diagram_focus(false);
                }
            }
        }

        let clicked_main_chat = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && !over_diff_pane
            && !over_diagram
            && !on_diagram_border;
        if clicked_main_chat {
            self.set_diff_pane_focus(false);
        }

        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && crate::tui::ui::viewport::pinned_todo_more_area().is_some_and(|area| {
                super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
            })
        {
            self.pinned_todos_expanded = !self.pinned_todos_expanded;
            crate::tui::ui::viewport::reset_pinned_todo_scroll();
            finish_mouse_event!(false, "pinned_todos_toggle");
        }

        if self.pinned_todos_expanded
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            )
            && crate::tui::ui::viewport::pinned_todo_scroll_area().is_some_and(|area| {
                super::super::layout_utils::point_in_rect(mouse.column, mouse.row, area)
            })
        {
            let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                -(Self::MOUSE_SCROLL_INTENT_LINES as isize)
            } else {
                Self::MOUSE_SCROLL_INTENT_LINES as isize
            };
            crate::tui::ui::viewport::scroll_pinned_todos(delta);
            finish_mouse_event!(false, "pinned_todos_scroll");
        }

        // A left press in the composer moves the caret first (native text-field
        // behavior), then falls through so the shared copy-selection machinery
        // can arm a drag anchor: click repositions the cursor, drag selects the
        // text being typed (issue #430).
        let clicked_input_cursor = if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        {
            input_area.and_then(|area| {
                input_ui::input_cursor_pos_from_screen(
                    self,
                    area,
                    input_ui::next_input_prompt_number(self),
                    mouse.column,
                    mouse.row,
                )
            })
        } else {
            None
        };
        if let Some(cursor_pos) = clicked_input_cursor {
            self.cursor_pos = cursor_pos.min(self.input.len());
            self.reset_tab_completion();
        }

        if let Some(scroll_only) = self.handle_copy_selection_mouse(mouse) {
            finish_mouse_event!(scroll_only, "copy_selection");
        }

        if clicked_input_cursor.is_some() {
            finish_mouse_event!(false, "input_cursor_click");
        }

        if self.diagram_pane_dragging {
            match mouse.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    if diagram_available {
                        self.diagram_pane_anim_start = None;
                        let is_side = matches!(
                            self.diagram_pane_position,
                            crate::config::DiagramPanePosition::Side
                        );
                        let new_ratio = if is_side {
                            if let (Some(messages_area), Some(diagram_area)) =
                                (current_messages_area, current_diagram_area)
                            {
                                let right_edge = diagram_area.x.saturating_add(diagram_area.width);
                                let total_width = right_edge.saturating_sub(messages_area.x);
                                let desired_width = right_edge.saturating_sub(mouse.column);
                                if desired_width == diagram_area.width || total_width == 0 {
                                    self.diagram_pane_ratio_target
                                } else {
                                    ((desired_width as u32 * 100) / total_width as u32) as u8
                                }
                            } else if terminal_width > 0 {
                                ((terminal_width.saturating_sub(mouse.column)) as u32 * 100
                                    / terminal_width as u32) as u8
                            } else {
                                self.diagram_pane_ratio_target
                            }
                        } else if !is_side && terminal_height > 0 {
                            (mouse.row as u32 * 100 / terminal_height as u32) as u8
                        } else {
                            self.diagram_pane_ratio_target
                        };
                        self.set_diagram_pane_ratio_immediate(new_ratio);
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    self.diagram_pane_dragging = false;
                }
                _ => {}
            }
            finish_mouse_event!(false, "diagram_dragging");
        }

        let mut handled_scroll = false;
        let mut immediate_redraw = false;
        if diagram_available
            && over_diagram
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
                    | MouseEventKind::ScrollLeft
                    | MouseEventKind::ScrollRight
            )
        {
            if mouse.modifiers.contains(KeyModifiers::CONTROL) {
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.adjust_diagram_zoom(10),
                    MouseEventKind::ScrollDown => self.adjust_diagram_zoom(-10),
                    _ => {}
                }
                self.set_diagram_focus(true);
                handled_scroll = true;
            } else {
                // Wheel input belongs to the pane under the pointer, even while
                // keyboard focus stays in chat. Do not fall through at pan limits.
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.pan_diagram(0, -1),
                    MouseEventKind::ScrollDown => self.pan_diagram(0, 1),
                    MouseEventKind::ScrollLeft => self.pan_diagram(-1, 0),
                    MouseEventKind::ScrollRight => self.pan_diagram(1, 0),
                    _ => {}
                }
                handled_scroll = true;
            }
        }

        if !handled_scroll
            && over_diff_pane
            && self.diff_pane_visible()
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
                    | MouseEventKind::ScrollLeft
                    | MouseEventKind::ScrollRight
            )
        {
            // Keep hover-scroll focus behavior for the shared right pane so users can keep typing
            // in chat while inspecting pinned content. But when the side panel is visible, redraw
            // immediately so scroll/pan feels responsive instead of waiting for the next tick.
            let side_panel_visible = self.side_panel.focused_page().is_some();
            if side_panel_visible && mouse.modifiers.contains(KeyModifiers::CONTROL) {
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.adjust_side_panel_image_zoom(10),
                    MouseEventKind::ScrollDown => self.adjust_side_panel_image_zoom(-10),
                    _ => {}
                }
            } else {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        self.enqueue_mouse_scroll(MouseScrollTarget::SidePane, -1);
                    }
                    MouseEventKind::ScrollDown => {
                        self.enqueue_mouse_scroll(MouseScrollTarget::SidePane, 1);
                    }
                    MouseEventKind::ScrollLeft if self.side_panel.focused_page().is_some() => {
                        self.pan_diff_pane_x(-1);
                    }
                    MouseEventKind::ScrollRight if self.side_panel.focused_page().is_some() => {
                        self.pan_diff_pane_x(1);
                    }
                    _ => {}
                }
            }
            immediate_redraw = side_panel_visible;
            handled_scroll = true;
        }

        if handled_scroll {
            finish_mouse_event!(!immediate_redraw, "hovered_pane_scroll");
        }

        if !question_active
            && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some(hash) =
                crate::tui::ui::panel_image_preview::image_at(mouse.column, mouse.row)
        {
            self.panel_image_preview = Some(hash);
            crate::tui::mermaid::clear_image_state();
            finish_mouse_event!(false, "open_panel_image_preview");
        }

        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && self.try_cycle_image_expand_at(mouse.column, mouse.row)
        {
            finish_mouse_event!(false, "cycle_image_expand");
        }

        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && self.try_toggle_swarm_expand_at(mouse.column, mouse.row)
        {
            finish_mouse_event!(false, "toggle_swarm_expand");
        }

        if !question_active
            && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some(target) =
                crate::tui::ui::file_changes_card::hit_target_at(mouse.column, mouse.row)
        {
            self.handle_file_change_card_click(target);
            finish_mouse_event!(false, "file_change_card_click");
        }

        if !question_active
            && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && crate::tui::ui::visible_expand_edit_badge_at(mouse.column, mouse.row)
            && super::input::handle_expand_edit_badge_shortcut(self, 'e')
        {
            finish_mouse_event!(false, "expand_edit_badge_click");
        }

        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some(target) = crate::tui::ui::visible_copy_target_at(mouse.column, mouse.row)
        {
            let success = super::helpers::copy_to_clipboard(&target.content);
            self.record_copy_badge_key_press(target.key);
            self.record_copy_badge_feedback(target.key, success);
            if success {
                self.set_status_notice(target.copied_notice);
            } else {
                self.set_status_notice(format!("Failed to copy {}", target.kind_label));
            }
            finish_mouse_event!(false, "copy_badge_click");
        }

        if !question_active
            && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some(tool_key) =
                crate::tui::ui::tool_toggle_target_from_screen(mouse.column, mouse.row)
        {
            self.toggle_tool_output_expand(&tool_key);
            finish_mouse_event!(false, "toggle_tool_output_expand");
        }

        if !question_active
            && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some((path, line_num)) =
                crate::tui::ui::file_link_target_from_screen(mouse.column, mouse.row)
            && self.open_file_in_side_panel(&path, line_num)
        {
            finish_mouse_event!(false, "open_file_link");
        }

        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
            && self.try_open_link_at(mouse.column, mouse.row)
        {
            finish_mouse_event!(false, "open_link");
        }

        if mouse.modifiers.contains(KeyModifiers::CONTROL)
            && let Some(direction) = match mouse.kind {
                MouseEventKind::ScrollUp => Some(1),
                MouseEventKind::ScrollDown => Some(-1),
                _ => None,
            }
            && self.try_zoom_inline_image_at(mouse.column, mouse.row, direction)
        {
            finish_mouse_event!(false, "inline_image_zoom");
        }

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.enqueue_mouse_scroll(MouseScrollTarget::Chat, -1);
                finish_mouse_event!(false, "chat_scroll_up");
            }
            MouseEventKind::ScrollDown => {
                self.enqueue_mouse_scroll(MouseScrollTarget::Chat, 1);
                finish_mouse_event!(false, "chat_scroll_down");
            }
            _ => {
                finish_mouse_event!(false, "unhandled_non_scroll");
            }
        }
    }

    /// Scroll the chat transcript up by `amount` lines.
    ///
    /// Returns `true` if the stored scroll position actually changed. Callers
    /// (e.g. the mouse-wheel queue) rely on this to avoid accumulating
    /// "phantom" scroll once the viewport is already pinned to the top.
    pub(super) fn scroll_up(&mut self, amount: usize) -> bool {
        // A user scroll supersedes a pending resize anchor.
        self.pending_resize_anchor = None;
        // Leaving the collapsed terminal-clear screen: drop the trailing Ctrl+L
        // spacer so scrolling up reveals the transcript immediately instead of
        // first having to travel back through a viewport of blank rows.
        if self.terminal_clear_collapsed() {
            self.display_messages.pop();
            self.bump_display_messages_version();
            self.request_full_repaint();
        }
        // While older compacted history is still settling on screen, the renderer
        // is anchored to a distance-from-bottom rather than `scroll_offset`. Keep
        // scrolling continuous by moving the anchor itself instead of a stale
        // offset the renderer is currently ignoring.
        if let Some(mut anchor) = self.pending_history_anchor {
            let total = super::super::ui::last_total_wrapped_lines();
            anchor.lines_from_bottom = anchor
                .lines_from_bottom
                .saturating_add(amount)
                .min(total.max(anchor.lines_from_bottom));
            self.pending_history_anchor = Some(anchor);
            self.auto_scroll_paused = true;
            self.maybe_queue_compacted_history_load();
            // Force a full repaint: ratatui's diff does not re-emit the trailing
            // cell after a wide grapheme (emoji/CJK) when the symbol is unchanged,
            // so terminals like kitty/foot leave a stale "ghost" char from the
            // previous frame. See ratatui issue #2357. Buffer invalidation re-emits
            // every cell without the ED2 clear escape that made images flicker
            // during scroll (issue #404).
            self.request_full_repaint();
            return true;
        }
        let before = (self.scroll_offset, self.auto_scroll_paused);
        let max = self.scroll_max_estimate();
        if !self.auto_scroll_paused {
            let rendered_max = super::super::ui::last_max_scroll();
            let current_abs = max.saturating_sub(self.scroll_offset);
            self.scroll_offset = current_abs.saturating_sub(amount);
            if rendered_max > 0 {
                self.scroll_offset = self.scroll_offset.min(rendered_max.saturating_sub(amount));
            }
        } else {
            self.scroll_offset = self.scroll_offset.saturating_sub(amount);
        }
        self.auto_scroll_paused = true;
        // If the upward scroll bottomed out against the top of the currently
        // loaded content, fold the unsatisfied intent into the prefetch as
        // overshoot so the newly loaded history scrolls into view smoothly.
        let overshoot = if self.scroll_offset == 0 { amount } else { 0 };
        self.maybe_queue_compacted_history_load_with_overshoot(overshoot);
        let changed = before != (self.scroll_offset, self.auto_scroll_paused);
        if changed {
            // See note above (ratatui #2357): force a clean repaint on scroll so
            // wide-grapheme trailing cells cannot leave a ghost character.
            self.request_full_repaint();
        }
        changed
    }

    pub(super) fn pause_chat_auto_scroll(&mut self) {
        // A user scroll supersedes a pending resize anchor.
        self.pending_resize_anchor = None;
        if self.auto_scroll_paused {
            return;
        }

        let max = self.scroll_max_estimate();

        self.scroll_offset = max.saturating_sub(self.scroll_offset.min(max));
        self.auto_scroll_paused = true;
    }

    /// Scroll the chat transcript down by `amount` lines.
    ///
    /// Returns `true` if the stored scroll position actually changed. When the
    /// view is already following the bottom this is a no-op and returns
    /// `false`, so the mouse-wheel queue does not accumulate phantom scroll
    /// that would later have to be undone before scrolling up moves the view.
    pub(super) fn scroll_down(&mut self, amount: usize) -> bool {
        // A user scroll supersedes a pending resize anchor.
        self.pending_resize_anchor = None;
        // Mirror `scroll_up`: while an older-history prepend is still settling,
        // the renderer is anchored to distance-from-bottom, so move the anchor
        // toward the bottom instead of a stale `scroll_offset`.
        if let Some(mut anchor) = self.pending_history_anchor {
            if anchor.lines_from_bottom == 0 {
                return false;
            }
            anchor.lines_from_bottom = anchor.lines_from_bottom.saturating_sub(amount);
            self.pending_history_anchor = Some(anchor);
            // ratatui #2357: clean repaint on scroll to avoid wide-grapheme ghosts.
            self.request_full_repaint();
            return true;
        }
        if !self.auto_scroll_paused {
            // Already pinned to the bottom: nothing further to scroll.
            return false;
        }
        let before = self.scroll_offset;
        let max = self.scroll_max_estimate();
        let rendered_max = super::super::ui::last_max_scroll();
        // The renderer's exact extent is the authoritative ceiling. Only fall
        // back to the (possibly inflated) estimate while streaming can leave
        // `rendered_max` stale at 0 even though there is content to scroll.
        let bottom_threshold = if rendered_max > 0 {
            rendered_max.min(max)
        } else if self.is_processing || !self.streaming.streaming_text.is_empty() {
            max
        } else {
            // Not streaming and nothing to scroll: we are already at the bottom.
            0
        };
        self.scroll_offset = self.scroll_offset.saturating_add(amount);
        let changed = if self.scroll_offset >= bottom_threshold
            && (self.transcript_view.is_none()
                || self.permission_dialog.is_some()
                || self.question_dialog.is_some()
                || self.model_access_dialog.is_some())
        {
            self.follow_chat_bottom();
            true
        } else {
            // Never let the stored offset grow past the largest offset that
            // still moves the rendered viewport. Otherwise scrolling down at
            // (or near) the bottom silently accumulates "phantom" offset that
            // later has to be undone before scrolling up moves the view again.
            self.scroll_offset = self.scroll_offset.min(bottom_threshold);
            self.scroll_offset != before
        };
        if changed {
            // ratatui #2357: clean repaint on scroll to avoid wide-grapheme ghosts.
            self.request_full_repaint();
        }
        changed
    }

    pub(super) fn follow_chat_bottom(&mut self) {
        self.unseen_chat_messages = 0;
        self.pending_history_anchor = None;
        // Resuming the tail drops any reading position captured for a resize.
        self.pending_resize_anchor = None;
        self.scroll_offset = 0;
        self.auto_scroll_paused = false;
        super::super::ui::request_tail_follow_snap();
    }

    pub(super) fn handle_jump_to_latest_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if !self.auto_scroll_paused || code != KeyCode::End || modifiers != KeyModifiers::CONTROL {
            return false;
        }
        self.follow_chat_bottom();
        self.request_full_repaint();
        true
    }

    pub(super) fn debug_scroll_up(&mut self, amount: usize) {
        self.scroll_up(amount);
    }

    pub(super) fn debug_scroll_down(&mut self, amount: usize) {
        self.scroll_down(amount);
    }

    pub(super) fn debug_scroll_top(&mut self) {
        self.scroll_offset = 0;
        self.auto_scroll_paused = true;
    }

    pub(super) fn debug_scroll_bottom(&mut self) {
        self.follow_chat_bottom();
    }
}
