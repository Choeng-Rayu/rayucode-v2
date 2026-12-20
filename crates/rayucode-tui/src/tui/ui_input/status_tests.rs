use super::*;
use ratatui::style::Modifier;

#[test]
fn repl_composer_rule_fits_the_model_in_display_cells() {
    let model = "local/模型名稱很長";
    for width in 0..=40 {
        let (rule, _) = composer_top_rule(model, None, width, Style::default());
        assert_eq!(rule.width(), width, "{rule}");
        assert!(!rule.to_string().contains('\n'));
    }
    assert!(
        composer_top_rule(model, None, 12, Style::default())
            .0
            .to_string()
            .contains('…')
    );
    assert_eq!(
        composer_top_rule("connecting…", None, 12, Style::default())
            .0
            .to_string(),
        "─".repeat(12)
    );
}

#[test]
fn repl_composer_top_rule_displays_renamed_session_beside_model_and_fits_all_widths() {
    let model = "claude-sonnet-4-5";
    let title = "Release planning";
    let (rule, model_shown) = composer_top_rule(model, Some(title), 72, Style::default());
    assert!(model_shown);
    assert_eq!(rule.width(), 72, "{rule}");
    let rendered = rule.to_string();
    assert!(rendered.starts_with('─'), "{rendered:?}");
    assert!(rendered.contains("Sonnet 4.5"), "{rendered:?}");
    assert!(rendered.contains(" Release planning "), "{rendered:?}");
    assert!(rendered.ends_with(" ──"), "{rendered:?}");
    assert!(
        rule.spans
            .iter()
            .any(|s| s.content.contains("Release planning")
                && s.style.add_modifier.contains(Modifier::REVERSED)),
        "renamed session badge should stand out with reversed highlight"
    );

    // Placeholder model still shows the renamed session badge without claiming model_shown.
    let (connecting_rule, connecting_model_shown) =
        composer_top_rule("connecting…", Some(title), 40, Style::default());
    assert!(!connecting_model_shown);
    assert_eq!(connecting_rule.width(), 40);
    assert!(connecting_rule.to_string().contains(" Release planning "));

    // Unicode + control chars fit every terminal width without panicking or overflowing.
    let cjk_title = "修復\n認證\t流程很長的名字";
    for width in 0..=80 {
        let (rule, _) =
            composer_top_rule("local/模型名稱", Some(cjk_title), width, Style::default());
        assert_eq!(rule.width(), width, "width={width}: {rule}");
        assert!(!rule.to_string().contains('\n'));
    }
}

#[test]
fn footer_left_line_shows_mode_shift_tab_and_details_hint_and_compacts_cleanly() {
    use crate::protocol::PermissionMode;
    for (mode, expected) in [
        (PermissionMode::FullManage, "Full Manage"),
        (PermissionMode::Plan, "Plan Mode"),
        (PermissionMode::Default, "Ask"),
        (PermissionMode::AcceptEdits, "Auto-edit"),
        (PermissionMode::Orchestrator, "Orchestrator"),
    ] {
        let (line, line_width) = footer_left_line(mode, Some("Ctrl+O details"), 100)
            .expect("wide footer fits full line");
        assert_eq!(line.width(), usize::from(line_width));
        let rendered = line.to_string();
        assert!(
            rendered
                .chars()
                .all(|ch| unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1) <= 1),
            "footer mode label should use single-cell glyphs without wide emoji gaps: {rendered:?}"
        );
        assert!(
            rendered.contains(expected)
                && rendered.contains("Shift+Tab")
                && rendered.contains("Ctrl+O details"),
            "expected {expected:?}, Shift+Tab, and Ctrl+O details in footer: {rendered:?}"
        );
    }

    // Medium width compacts gracefully while still showing mode and hint.
    let (medium, _) =
        footer_left_line(PermissionMode::FullManage, Some("Ctrl+O details"), 60).unwrap();
    let medium_text = medium.to_string();
    assert!(medium_text.contains("Full Manage"), "{medium_text:?}");
    assert!(medium_text.contains("Ctrl+O details"), "{medium_text:?}");

    // Every width leaves room for right-aligned facts or returns None when ultra-narrow.
    for width in 0..=120u16 {
        if let Some((line, line_width)) =
            footer_left_line(PermissionMode::Orchestrator, Some("Ctrl+O details"), width)
        {
            assert_eq!(line.width(), usize::from(line_width));
            assert!(line_width + 27 <= width, "width={width}, left={line_width}");
        }
    }
    assert!(footer_left_line(PermissionMode::Orchestrator, Some("Ctrl+O details"), 12).is_none());
}

#[test]
fn repl_composer_draws_the_draft_bang_once() {
    let (lines, cursor_row, cursor_col) =
        wrap_input_text("!pwd", 4, 12, "9", SHELL_PROMPT_INDENT, Color::Magenta, 2);
    assert_eq!(lines[0].to_string(), "9 !pwd");
    assert_eq!((cursor_row, cursor_col), (0, 4));
    assert_eq!(lines[0].spans[2].style.fg, Some(Color::Magenta));
}

fn background_row(
    label: &str,
    status: crate::tui::BackgroundTaskRowStatus,
) -> crate::tui::BackgroundTaskRow {
    crate::tui::BackgroundTaskRow {
        task_id: label.into(),
        label: label.into(),
        percent: None,
        status,
        completed_at: None,
    }
}

#[test]
fn background_status_keeps_all_running_intents_after_launch_returns() {
    use crate::tui::BackgroundTaskRowStatus::*;
    let tasks = [
        background_row("Run tests", Running),
        background_row("Build app", Running),
        background_row("Already done", Completed),
        background_row("Old failure", Failed),
    ];
    let text = status_with_background_tasks(Line::from("thinking…"), &tasks, 120, true).to_string();
    assert_eq!(text, "thinking… · bg 2: Run tests · Build app");
    let idle = status_with_background_tasks(Line::from("idle tip"), &tasks, 120, false).to_string();
    assert_eq!(idle, "bg 2: Run tests · Build app");
    assert_eq!(
        status_with_background_tasks(Line::from("thinking…"), &tasks[2..], 120, true).to_string(),
        "thinking…"
    );
}

#[test]
fn background_status_fits_unicode_cells_and_keeps_background_visible() {
    let tasks = [background_row(
        "Run 界\n tests\tand more",
        crate::tui::BackgroundTaskRowStatus::Running,
    )];
    for width in 0..120 {
        for processing in [false, true] {
            let line = status_with_background_tasks(
                Line::from("foreground 界 intent ".repeat(10)),
                &tasks,
                width,
                processing,
            );
            assert!(line.width() <= width, "width={width}: {line}");
            let text = line.to_string();
            assert!(!text.contains('\n') && !text.contains('\t'), "{text}");
            if width >= 24 {
                assert!(text.contains("bg 1:"), "width={width}: {text}");
            }
        }
    }
}

#[test]
fn overscroll_directory_transition_only_shows_real_moves() {
    assert_eq!(
        overscroll_directory_transition(None, Some("/a/start")),
        Some("/a/start".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/a/start/"), Some("/a/start")),
        Some("/a/start".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/a/start"), Some("/b/current")),
        Some("/a/start → /b/current".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/a/start"), None),
        None
    );
    assert_eq!(
        overscroll_directory_transition(Some("/"), Some("/b")),
        Some("/ → /b".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/one/a/b"), Some("/two/a/b")),
        Some("/one/a/b → /two/a/b".into())
    );
}

#[test]
fn overscroll_directory_transition_fits_unicode_terminal_widths() {
    let data = crate::tui::info_widget::InfoWidgetData {
        original_working_dir: Some("/projects/起点".into()),
        working_dir: Some("/projects/現在".into()),
        ..Default::default()
    };
    let wide = preview_overscroll_line(&data, 100);
    let text = wide
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(text.contains("/projects/起点 → /projects/現在"), "{text}");
    for width in 0..80 {
        assert!(preview_overscroll_line(&data, width).width() <= width as usize);
    }
}

#[test]
fn image_tags_are_colored_without_changing_input_geometry() {
    for width in [3, 8, 80] {
        let input = "界 [image 1] hi [image 22]";
        let (lines, cursor_line, cursor_col) = wrap_input_text_with_images(
            input,
            input.len(),
            width,
            "1",
            "> ",
            Color::White,
            3,
            &|_| true,
        );
        let segments = wrap_input_segments(input, width);
        let mut highlighted = String::new();
        for (index, line) in lines.iter().enumerate() {
            let prefix = if index == 0 { 2 } else { 1 };
            let spans = &line.spans[prefix..];
            assert_eq!(
                spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>(),
                segments[index].text
            );
            for span in spans {
                if span.style.fg == Some(rgb(102, 204, 221)) {
                    assert!(span.style.add_modifier.contains(Modifier::BOLD));
                    highlighted.push_str(&span.content);
                }
            }
        }
        assert_eq!(highlighted, "[image 1][image 22]");
        assert_eq!(cursor_line, segments.len() - 1);
        assert_eq!(cursor_col, segments.last().unwrap().display_width);
    }
}

#[test]
fn malformed_image_tags_remain_plain_text() {
    let input = "[image ] [image x] [image 1 [image ２]";
    let (lines, _, _) = wrap_input_text(input, 0, 80, "1", "> ", Color::White, 3);
    assert!(
        lines[0].spans[2..]
            .iter()
            .all(|span| span.style == Style::default())
    );
}

#[test]
fn image_tags_warn_when_payload_is_missing() {
    let input = "[image 1] [image 2] [image 0] [image 999999999999999999999999999999]";
    let (lines, _, _) =
        wrap_input_text_with_images(input, 0, 100, "1", "> ", Color::White, 3, &|number| {
            number == 2
        });
    let tags: Vec<_> = lines[0]
        .spans
        .iter()
        .filter(|span| span.content.starts_with("[image"))
        .collect();
    assert_eq!(tags.len(), 4);
    for (index, tag) in tags.iter().enumerate() {
        assert_eq!(
            tag.style.fg,
            Some(if index == 1 {
                rgb(102, 204, 221)
            } else {
                rgb(255, 193, 7)
            })
        );
    }
}

#[test]
fn live_processing_line_uses_real_tokens_transport_and_tool_intent() {
    let mut status = crate::protocol::SwarmLiveStatus {
        phase: "running_tool".into(),
        elapsed_ms: 12_300,
        input_tokens: Some(12_345),
        output_tokens: Some(456),
        connection_type: Some("websocket/persistent-reuse".into()),
        tool_name: Some("bash".into()),
        tool_intent: Some("Verify 界\noutput".into()),
        ..Default::default()
    };
    let line = live_processing_status_line(&status, Some(0.0), "⠋");
    let text = line.to_string();
    assert!(text.contains("running bash · Verify 界 output"), "{text}");
    assert!(
        text.contains("↑12k ↓456") && text.contains("existing websocket") && text.contains("12s"),
        "{text}"
    );
    assert_eq!(line.spans[0].style.fg, Some(ai_color()));
    assert!(!text.contains('\n'));
    status.phase = "streaming".into();
    status.output_tps_milli = Some(12_500);
    assert!(
        live_processing_status_line(&status, None, "⠋")
            .to_string()
            .contains("12.5 tps")
    );
    status.input_tokens = None;
    status.output_tokens = None;
    status.connection_type = None;
    let text = live_processing_status_line(&status, None, "⠋").to_string();
    assert!(!text.contains('↑') && !text.contains("websocket"));
    status.phase = "stopped".into();
    status.stop_reason = Some("Rate limit\nretry later".into());
    let text = live_processing_status_line(&status, None, "⠋").to_string();
    assert!(text.contains("Rate limit retry later") && !text.contains('⠋'));
}

#[test]
fn overscroll_merges_cloud_machine_with_dir_and_fits_narrow() {
    let text =
        |spans: &[Span<'static>]| spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    let facts = OverscrollFacts {
        machine: Some("rayu-cloud".into()),
        dir: Some("~/rayu".into()),
        branch: None,
        git: None,
        context: None,
        account_remaining: None,
        auth: None,
        provider: None,
        model: Some("Opus".into()),
        effort: None,
    };
    let (wide, _) = overscroll_fit_facts(&facts, 80);
    assert_eq!(text(&wide), "☁ rayu-cloud:~/rayu Opus");
    let (narrow, fit) = overscroll_fit_facts(&facts, 14);
    assert!(fit);
    assert_eq!(text(&narrow), "☁ ~/rayu Opus");
    let (tiny, _) = overscroll_fit_facts(&facts, 12);
    assert_eq!(text(&tiny), "☁ rayu Opus");
    let local = OverscrollFacts {
        machine: None,
        ..facts
    };
    let (spans, _) = overscroll_fit_facts(&local, 80);
    assert!(!text(&spans).contains('☁'));
}
#[test]
fn overscroll_context_shows_small_bar_and_counts_and_compacts_when_narrow() {
    let facts = OverscrollFacts {
        machine: None,
        dir: Some("~/rayu".into()),
        branch: None,
        git: None,
        context: Some((74_000, 256_000)),
        account_remaining: None,
        auth: None,
        provider: None,
        model: Some("Opus".into()),
        effort: None,
    };
    for width in [16, 40, 200] {
        let (spans, fits) = overscroll_fit_facts(&facts, width);
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert!(fits, "{width}: {text}");
        assert!(text.contains("29%"), "{width}: {text}");
        if width >= 40 {
            assert!(text.contains("74k/256k ▰▱▱▱ 29% used"), "{width}: {text}");
        } else {
            assert!(!text.contains("74k"), "{width}: {text}");
            assert!(!text.contains('▰') && !text.contains('▱'));
        }
    }
    for (used, limit, expected, color) in [
        (0, 0, "0%", rgb(100, 200, 100)),
        (50, 100, "50%", rgb(255, 200, 100)),
        (80, 100, "80%", rgb(255, 100, 100)),
        (200, 100, "100%", rgb(255, 100, 100)),
    ] {
        let span = overscroll_context_percentage(used, limit);
        assert_eq!(span.content, expected);
        assert_eq!(span.style.fg, Some(color));
    }
}

#[test]
fn overscroll_account_remaining_uses_available_matching_subscription_limits() {
    use crate::tui::info_widget::{AuthMethod, InfoWidgetData, UsageInfo, UsageProvider};
    let mut data = InfoWidgetData::default();
    assert_eq!(overscroll_account_remaining(&data), None);
    data.auth_method = AuthMethod::OpenAIOAuth;
    data.usage_info = Some(UsageInfo {
        provider: UsageProvider::OpenAI,
        available: true,
        five_hour: 0.25,
        seven_day: 0.60,
        ..Default::default()
    });
    assert_eq!(overscroll_account_remaining(&data), Some(40));
    data.usage_info.as_mut().unwrap().spark = Some(0.8);
    assert_eq!(overscroll_account_remaining(&data), Some(20));
    data.usage_info.as_mut().unwrap().available = false;
    assert_eq!(overscroll_account_remaining(&data), None);
    data.usage_info.as_mut().unwrap().limit_reached = true;
    assert_eq!(overscroll_account_remaining(&data), Some(0));
    data.auth_method = AuthMethod::OpenAIApiKey;
    assert_eq!(overscroll_account_remaining(&data), None);
    data.auth_method = AuthMethod::AnthropicOAuth;
    assert_eq!(overscroll_account_remaining(&data), None);
    let info = data.usage_info.as_mut().unwrap();
    info.provider = UsageProvider::Anthropic;
    info.available = true;
    info.limit_reached = false;
    info.spark = None;
    assert_eq!(overscroll_account_remaining(&data), Some(40));
    data.usage_info.as_mut().unwrap().five_hour = f32::NAN;
    assert_eq!(overscroll_account_remaining(&data), None);
}

#[test]
fn overscroll_context_formats_small_and_large_token_counts() {
    for (tokens, expected) in [
        (0, "0"),
        (999, "999"),
        (1_234, "1.2k"),
        (74_000, "74k"),
        (256_000, "256k"),
        (1_000_000, "1.0M"),
    ] {
        assert_eq!(overscroll_format_tokens(tokens), expected);
    }
}

#[test]
fn reset_status_hint_requires_openai_oauth_and_fresh_exhausted_account() {
    use crate::tui::info_widget::AuthMethod;
    let mut usage = crate::usage::OpenAIUsageData {
        openai_reset_credits: Some(crate::usage::OpenAiResetCredits {
            available_count: 2,
            available_expirations: Vec::new(),
            account_label: Some("work".into()),
            ordinary_usage_allowed: Some(false),
        }),
        fetched_at: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("work")),
        Some("2 resets available · expiry unknown · /reset".to_owned())
    );
    for auth in [
        AuthMethod::OpenAIApiKey,
        AuthMethod::AnthropicOAuth,
        AuthMethod::Unknown,
    ] {
        assert_eq!(openai_reset_status_hint(auth, &usage, Some("work")), None);
    }
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("other")),
        None
    );
    usage
        .openai_reset_credits
        .as_mut()
        .unwrap()
        .ordinary_usage_allowed = Some(true);
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("work")),
        None
    );
    usage
        .openai_reset_credits
        .as_mut()
        .unwrap()
        .ordinary_usage_allowed = Some(false);
    usage.fetched_at = None;
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("work")),
        None
    );
}

#[test]
fn reset_status_hint_lists_each_expiry_and_marks_missing_metadata() {
    use crate::tui::info_widget::AuthMethod;
    let mut usage = crate::usage::OpenAIUsageData {
        openai_reset_credits: Some(crate::usage::OpenAiResetCredits {
            available_count: 4,
            available_expirations: vec![
                Some("2099-05-01T03:30:00+03:00".into()),
                Some("2099-06-01T00:00:00Z".into()),
                Some("not-a-date".into()),
            ],
            account_label: None,
            ordinary_usage_allowed: Some(false),
        }),
        fetched_at: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, None).unwrap(),
        format!(
            "4 resets available · expires in {} · /reset",
            crate::usage::format_reset_time("2099-05-01T00:30:00Z")
        )
    );
    let credits = usage.openai_reset_credits.as_mut().unwrap();
    credits.available_count = 1;
    credits.available_expirations = vec![None];
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, None).unwrap(),
        "1 reset available · expiry unknown · /reset"
    );
    usage.openai_reset_credits.as_mut().unwrap().available_count = 0;
    assert!(openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, None).is_none());
}

#[test]
fn swarm_effort_model_status_uses_shared_label() {
    assert_eq!(
        overscroll_short_reasoning("swarm"),
        Some(crate::tui::app::effort_display_label("swarm"))
    );
    assert_eq!(overscroll_short_reasoning(" high "), Some("high"));
    assert_eq!(overscroll_short_reasoning(" "), None);
}

#[test]
fn running_tool_header_emphasizes_detail_over_tool_name() {
    let accent = Color::Rgb(12, 34, 56);
    let spans = running_tool_header_spans("*", "bash", Some("cargo test"), accent);

    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content.as_ref(), "*");
    assert_eq!(spans[0].style.fg, Some(accent));
    assert_eq!(spans[1].content.as_ref(), " running bash");
    assert_eq!(spans[1].style.fg, Some(dim_color()));
    assert!(!spans[1].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(spans[2].content.as_ref(), " · cargo test");
    assert_eq!(spans[2].style.fg, Some(accent));
    assert!(spans[2].style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn visual_line_move_follows_soft_wrapped_rows() {
    // 20 chars, width 10 => two visual rows, no newline in the input.
    let input = "abcdefghijklmnopqrst";
    // Cursor at col 3 of row 1 (char 13) moving up lands on col 3 of row 0.
    assert_eq!(visual_line_move(input, 13, 10, -1), Some(3));
    // And back down again.
    assert_eq!(visual_line_move(input, 3, 10, 1), Some(13));
    // Already on the first/last row => None so history recall can take over.
    assert_eq!(visual_line_move(input, 3, 10, -1), None);
    assert_eq!(visual_line_move(input, 13, 10, 1), None);
}

#[test]
fn visual_line_move_clamps_to_shorter_target_row() {
    let input = "abcdefghij\nxy";
    // Cursor at end of the short second row, up goes to col 2 of row 0.
    assert_eq!(visual_line_move(input, input.len(), 10, -1), Some(2));
    // From far along row 0, down clamps to the end of the short row.
    assert_eq!(visual_line_move(input, 8, 10, 1), Some(input.len()));
}

#[test]
fn overscroll_provider_display_is_credential_neutral() {
    // The credential (OAuth vs API key) is reported by the adjacent auth
    // chip from canonical resolution; the provider name must not bake in a
    // credential or the two can contradict (e.g. "Claude OAuth · API key").
    assert_eq!(overscroll_provider_display("claude"), "Claude");
    assert_eq!(overscroll_provider_display("anthropic"), "Anthropic");
    assert!(!overscroll_provider_display("claude").contains("OAuth"));
    assert!(!overscroll_provider_display("anthropic").contains("API"));
}

#[test]
fn session_history_warning_is_clear_and_occasional() {
    assert!(occasional_session_history_warning(249_999, 0, None, 100, 0).is_none());
    assert!(occasional_session_history_warning(300_000, 0, None, 63, 0).is_none());
    assert!(occasional_session_history_warning(300_000, 0, None, 100, 10).is_none());
    assert!(occasional_session_history_warning(199_999, 0, Some(200_000), 100, 0).is_none());
    assert!(occasional_session_history_warning(300_000, 0, Some(400_000), 100, 0).is_none());
    assert!(occasional_session_history_warning(450_000, 0, Some(400_000), 100, 0).is_none());

    let warning = occasional_session_history_warning(2_500_000, 4, Some(500_000), 100, 0)
        .expect("large sessions should get a brief reminder");
    assert!(warning.contains("Session history: 2.5M tokens processed and 4 compacts"));
    assert!(warning.contains("/clear starts fresh context"));
    assert!(!warning.contains("Context usage"));
}

#[test]
fn command_suggestion_window_start_scrolls_after_visible_limit() {
    let limit = app::COMMAND_SUGGESTION_VISIBLE_LIMIT;
    assert_eq!(command_suggestion_window_start(0, limit + 3, limit), 0);
    assert_eq!(
        command_suggestion_window_start(limit - 1, limit + 3, limit),
        0
    );
    assert_eq!(command_suggestion_window_start(limit, limit + 3, limit), 1);
    assert_eq!(
        command_suggestion_window_start(limit + 2, limit + 3, limit),
        3
    );
    assert_eq!(command_suggestion_window_start(8, 10, 2), 7);
}

#[test]
fn command_suggestions_overlay_prefers_space_above_input() {
    let frame = Rect::new(0, 0, 80, 20);
    let input_area = Rect::new(0, 10, 80, 1);

    assert_eq!(
        command_suggestions_overlay_rect(input_area, 3, frame, true),
        Some(Rect::new(0, 7, 80, 3))
    );
    assert_eq!(
        command_suggestions_overlay_rect(input_area, 3, frame, false),
        Some(Rect::new(0, 11, 80, 3))
    );
}

#[test]
fn command_suggestions_overlay_flips_above_at_terminal_bottom() {
    let frame = Rect::new(0, 0, 80, 20);
    let input_area = Rect::new(0, 19, 80, 1);

    assert_eq!(
        command_suggestions_overlay_rect(input_area, 3, frame, false),
        Some(Rect::new(0, 16, 80, 3))
    );
}

#[test]
fn command_suggestions_overlay_handles_zero_lines_and_no_space() {
    let frame = Rect::new(0, 0, 80, 20);
    let input_area = Rect::new(0, 10, 80, 1);
    assert_eq!(
        command_suggestions_overlay_rect(input_area, 0, frame, true),
        None
    );

    // Input fills the whole frame: nowhere to float, so no popover.
    let full = Rect::new(0, 0, 80, 20);
    assert_eq!(command_suggestions_overlay_rect(full, 3, frame, true), None);
}

#[test]
fn batch_progress_spans_use_batch_chroma_for_initial_count() {
    let mut spans = Vec::new();
    let anim_color = rgb(12, 34, 56);

    append_batch_progress_spans(&mut spans, anim_color, None, Some(3));

    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content.as_ref(), " · 0/3 done");
    assert_eq!(spans[0].style.fg, Some(anim_color));
    assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn batch_progress_spans_make_last_completed_explicit() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 3,
            completed: 1,
            last_completed: Some("read".to_string()),
            running: Vec::new(),
            subcalls: Vec::new(),
        }),
        Some(3),
    );

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), " · 1/3 done");
    assert_eq!(spans[1].content.as_ref(), " · last done: read");
}

#[test]
fn batch_progress_spans_hide_last_completed_when_batch_finished() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 3,
            completed: 3,
            last_completed: Some("read".to_string()),
            running: Vec::new(),
            subcalls: Vec::new(),
        }),
        Some(3),
    );

    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content.as_ref(), " · 3/3 done");
}

#[test]
fn batch_progress_spans_show_running_subcall_detail() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 2,
            completed: 0,
            last_completed: None,
            running: vec![crate::message::ToolCall {
                id: "batch-1-bash".to_string(),
                name: "bash".to_string(),
                input: serde_json::json!({"command": "cargo test -p rayucode"}),
                intent: None,
                thought_signature: None,
            }],
            subcalls: Vec::new(),
        }),
        Some(2),
    );

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), " · 0/2 done");
    assert_eq!(spans[1].content.as_ref(), " · running: #1 bash");
}

#[test]
fn batch_progress_spans_show_multiple_running_subcalls() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 3,
            completed: 0,
            last_completed: None,
            running: vec![
                crate::message::ToolCall {
                    id: "batch-2-grep".to_string(),
                    name: "grep".to_string(),
                    input: serde_json::json!({"pattern": "foo", "path": "src"}),
                    intent: None,
                    thought_signature: None,
                },
                crate::message::ToolCall {
                    id: "batch-1-bash".to_string(),
                    name: "bash".to_string(),
                    input: serde_json::json!({"command": "cargo build --release --workspace"}),
                    intent: None,
                    thought_signature: None,
                },
                crate::message::ToolCall {
                    id: "batch-3-read".to_string(),
                    name: "read".to_string(),
                    input: serde_json::json!({"file_path": "README.md"}),
                    intent: None,
                    thought_signature: None,
                },
            ],
            subcalls: Vec::new(),
        }),
        Some(3),
    );

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), " · 0/3 done");
    assert_eq!(spans[1].content.as_ref(), " · running: #1 bash +2");
}

#[test]
fn connection_phase_waiting_label_is_generic_response_wait() {
    assert_eq!(
        connection_phase_label(&ConnectionPhase::WaitingForResponse),
        "waiting for response"
    );
}

#[test]
fn streaming_liveness_label_shows_quiet_stream_warning_before_message_end() {
    assert_eq!(
        streaming_liveness_label("4.2s".to_string(), Some(3.4), false),
        "(no tokens 3s) · 4.2s"
    );
    assert_eq!(
        streaming_liveness_label("12.0s".to_string(), Some(12.1), false),
        "(stalled 12s) · 12.0s"
    );
}

#[test]
fn streaming_liveness_label_suppresses_quiet_stream_warning_after_message_end() {
    assert_eq!(
        streaming_liveness_label("4.2s".to_string(), Some(3.4), true),
        "4.2s"
    );
    assert_eq!(
        streaming_liveness_label("12.0s".to_string(), Some(12.1), true),
        "12.0s"
    );
}

#[test]
fn streaming_status_spans_keep_spinner_while_finalizing() {
    let spans = streaming_status_spans("⠋", "4.2s".to_string(), false, false, " · +1 queued");

    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content.as_ref(), "⠋");
    assert_eq!(spans[1].content.as_ref(), " 4.2s");
    assert_eq!(spans[2].content.as_ref(), " · +1 queued");
}

#[test]
fn streaming_status_spans_keep_spinner_after_message_end_while_finalizing() {
    let spans = streaming_status_spans("⠋", "finalizing".to_string(), true, false, "");

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), "⠋");
    assert_eq!(spans[1].content.as_ref(), " finalizing");
}

#[test]
fn push_queued_suffix_appends_only_when_present() {
    let mut spans: Vec<Span<'static>> = Vec::new();
    push_queued_suffix(&mut spans, "");
    assert!(spans.is_empty(), "empty suffix should add no span");

    push_queued_suffix(&mut spans, " · +2 queued");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content.as_ref(), " · +2 queued");
    assert_eq!(spans[0].style.fg, Some(queued_color()));
}

#[test]
fn display_connection_type_uses_reader_friendly_labels() {
    assert_eq!(display_connection_type("https/sse"), "https");
    assert_eq!(
        display_connection_type("websocket/persistent-fresh"),
        "websocket"
    );
    assert_eq!(
        display_connection_type("websocket/persistent-reuse"),
        "existing websocket"
    );
}

#[test]
fn normalize_status_detail_uses_reader_friendly_labels() {
    assert_eq!(
        normalize_status_detail("fresh websocket").as_deref(),
        Some("opening websocket")
    );
    assert_eq!(
        normalize_status_detail("reusing websocket").as_deref(),
        Some("using existing websocket")
    );
    assert_eq!(
        normalize_status_detail("websocket healthcheck").as_deref(),
        Some("verifying websocket")
    );
    assert_eq!(
        normalize_status_detail("https fallback").as_deref(),
        Some("using https fallback")
    );
}

#[test]
fn collect_transport_context_labels_dedupes_overlapping_transport_text() {
    assert_eq!(
        collect_transport_context_labels(
            normalize_status_detail("reusing websocket"),
            Some(display_connection_type("websocket/persistent-reuse")),
            Some("OpenRouter".to_string())
        ),
        vec![
            "using existing websocket".to_string(),
            "via OpenRouter".to_string()
        ]
    );

    assert_eq!(
        collect_transport_context_labels(
            normalize_status_detail("https fallback"),
            Some(display_connection_type("https/sse")),
            None,
        ),
        vec!["using https fallback".to_string()]
    );
}

#[test]
fn composer_mode_detects_shell_input_before_commands() {
    assert_eq!(
        composer_mode(" ! cargo test ", false),
        ComposerMode::ShellLocal
    );
    assert_eq!(
        composer_mode("! cargo test", true),
        ComposerMode::ShellRemote
    );
    assert_eq!(composer_mode(" /help", false), ComposerMode::SlashCommand);
    assert_eq!(composer_mode("hello", false), ComposerMode::Chat);
}

#[test]
fn shell_mode_hint_reflects_execution_target() {
    assert_eq!(
        shell_mode_hint(ComposerMode::ShellLocal),
        Some("  shell mode · Enter runs locally")
    );
    assert_eq!(
        shell_mode_hint(ComposerMode::ShellRemote),
        Some("  shell mode · Enter runs on server")
    );
    assert_eq!(shell_mode_hint(ComposerMode::Chat), None);
}

#[test]
fn shell_mode_color_is_distinct() {
    assert_eq!(shell_mode_color(), rgb(253, 93, 177));
}

#[test]
fn normalize_repaint_sensitive_notice_text_drops_warning_variation_selector() {
    assert_eq!(
        normalize_repaint_sensitive_notice_text("⚠️ File activity: read lines 1-9"),
        "⚠ File activity: read lines 1-9"
    );
    assert_eq!(
        normalize_repaint_sensitive_notice_text("all clear"),
        "all clear"
    );
}

fn voice_preview(recording: bool, levels: Vec<f32>) -> crate::tui::VoiceComposerPreview {
    crate::tui::VoiceComposerPreview {
        recording,
        elapsed_secs: 7,
        levels,
        live: "hello world".into(),
        hint: "Ctrl+Space send · Esc cancel".into(),
    }
}

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn voice_waveform_row_never_exceeds_width() {
    use unicode_width::UnicodeWidthStr;
    let preview = voice_preview(true, vec![0.1; 64]);
    for width in [0usize, 5, 12, 20, 40, 80, 200] {
        let text = line_text(&voice_waveform_line(&preview, width));
        assert!(text.width() <= width.max(1), "width {width}: {text:?}");
    }
    let wide = line_text(&voice_waveform_line(&preview, 120));
    assert!(
        wide.contains("0:07") && wide.contains("Esc cancel"),
        "{wide}"
    );
    let narrow = line_text(&voice_waveform_line(&preview, 20));
    assert!(!narrow.contains("Esc"), "hint dropped first: {narrow}");
    let transcribing = line_text(&voice_waveform_line(&voice_preview(false, vec![]), 80));
    assert!(transcribing.contains("Transcribing"), "{transcribing}");
}

#[test]
fn voice_waveform_is_newest_on_the_right_and_padded() {
    let preview = voice_preview(true, vec![0.0, 0.0, 1.0]);
    let text = line_text(&voice_waveform_line(&preview, 40));
    assert!(text.contains('·'), "short history pads on the left: {text}");
    let wave_end = text.trim_end_matches(|c: char| !"▁▂▃▄▅▆▇█".contains(c));
    assert!(wave_end.ends_with('█'), "{text}");
}

#[test]
fn voice_ghost_text_wraps_after_input_without_moving_cursor() {
    let style = Style::default().italic();
    let (lines, cursor_line, cursor_col) = wrap_input_text_with_ghost(
        "fix",
        3,
        100,
        "1",
        "> ",
        Color::White,
        3,
        &|_| false,
        &|_| false,
        Some(("the bug", style)),
    );
    assert_eq!((cursor_line, cursor_col), (0, 3));
    let text = line_text(&lines[0]);
    assert!(text.ends_with("fix the bug"), "{text}");
    let ghost = lines[0].spans.last().unwrap();
    assert_eq!(ghost.content.as_ref(), " the bug");
    assert!(ghost.style.add_modifier.contains(Modifier::ITALIC));
}

#[test]
fn pasted_text_pills_are_colored_without_changing_input_geometry() {
    for width in [8, 20, 100] {
        let input = "界 [Pasted text #1 +13 lines] and [Pasted text #2 +350 chars]";
        let (lines, cursor_line, cursor_col) = wrap_input_text_with_ghost(
            input,
            input.len(),
            width,
            "1",
            "> ",
            Color::White,
            3,
            &|_| false,
            &|number| number == 1 || number == 2,
            None,
        );
        let segments = wrap_input_segments(input, width);
        let mut highlighted = String::new();
        for (index, line) in lines.iter().enumerate() {
            let prefix = if index == 0 { 2 } else { 1 };
            let spans = &line.spans[prefix..];
            assert_eq!(
                spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>(),
                segments[index].text
            );
            for span in spans {
                if span.style.fg == Some(rgb(130, 190, 255)) {
                    assert!(span.style.add_modifier.contains(Modifier::BOLD));
                    highlighted.push_str(&span.content);
                }
            }
        }
        assert_eq!(
            highlighted,
            "[Pasted text #1 +13 lines][Pasted text #2 +350 chars]"
        );
        assert_eq!(cursor_line, segments.len() - 1);
        assert_eq!(cursor_col, segments.last().unwrap().display_width);
    }
}

#[test]
fn pasted_text_pills_warn_when_unbacked_and_ignore_malformed_tags() {
    let input = "[Pasted text #1 +13 lines] [Pasted text #2 +1 line] [Pasted text #] [Pasted text #1 +x lines]";
    let (lines, _, _) = wrap_input_text_with_ghost(
        input,
        0,
        120,
        "1",
        "> ",
        Color::White,
        3,
        &|_| false,
        &|number| number == 1,
        None,
    );
    let attached_span = lines[0]
        .spans
        .iter()
        .find(|s| s.content == "[Pasted text #1 +13 lines]")
        .expect("attached pasted pill");
    assert_eq!(attached_span.style.fg, Some(rgb(130, 190, 255)));

    let unbacked_span = lines[0]
        .spans
        .iter()
        .find(|s| s.content == "[Pasted text #2 +1 line]")
        .expect("unbacked pasted pill");
    assert_eq!(unbacked_span.style.fg, Some(rgb(255, 193, 7)));

    // Malformed tags remain plain unstyled text.
    assert!(
        lines[0]
            .spans
            .iter()
            .any(|s| { s.content.contains("[Pasted text #]") && s.style == Style::default() })
    );
}

#[test]
fn overscroll_fit_facts_with_activity_compacts_badge_with_facts_across_widths() {
    use crate::protocol::{AgentAttention, AgentAttentionKind, ProjectActivitySummary};
    use unicode_width::UnicodeWidthStr;

    let facts = OverscrollFacts {
        machine: None,
        dir: Some("~/rayucode-v2".into()),
        branch: Some("main".into()),
        git: Some(crate::tui::info_widget::GitInfo {
            branch: "main".into(),
            modified: 3,
            staged: 1,
            untracked: 0,
            ahead: 1,
            behind: 0,
            ..Default::default()
        }),
        context: Some((74_000, 256_000)),
        account_remaining: Some(80),
        auth: Some(("OAuth", Color::Cyan)),
        provider: Some("Anthropic".into()),
        model: Some("Opus 4.6".into()),
        effort: Some("high".into()),
    };
    let summary = ProjectActivitySummary {
        active_agents: 2,
        total_agents: 3,
        running_bg_tasks: 1,
        attention_count: 1,
        primary_attention: Some(AgentAttention {
            kind: AgentAttentionKind::Permission,
            summary: "cargo test".into(),
            request_id: Some("req-1".into()),
            since_epoch_ms: None,
        }),
        ..Default::default()
    };

    for width in [50usize, 60, 80, 100, 120] {
        let spans = overscroll_fit_facts_with_activity(&facts, &summary, true, false, width);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        let w = text.width();
        assert!(w <= width, "width={width} overflowed ({w}): {text:?}");
        assert!(
            !text.starts_with(" │ "),
            "width={width} had stray leading separator: {text:?}"
        );
        assert!(
            text.contains("Opus 4.6"),
            "width={width} dropped model while compacting activity badge: {text:?}"
        );
        assert!(
            text.contains("29%"),
            "width={width} dropped context % while compacting activity badge: {text:?}"
        );
        assert!(
            text.contains("⚠1"),
            "width={width} dropped attention indicator: {text:?}"
        );
        if width >= 80 {
            assert!(
                text.contains("main"),
                "width={width} dropped git branch prematurely before compacting badge: {text:?}"
            );
        }
    }
}

#[test]
fn overscroll_fit_facts_with_activity_omits_separator_when_facts_empty() {
    use crate::protocol::ProjectActivitySummary;
    use unicode_width::UnicodeWidthStr;

    let empty_facts = OverscrollFacts {
        machine: None,
        dir: None,
        branch: None,
        git: None,
        context: None,
        account_remaining: None,
        auth: None,
        provider: None,
        model: None,
        effort: None,
    };
    let summary = ProjectActivitySummary {
        active_agents: 2,
        total_agents: 2,
        attention_count: 1,
        ..Default::default()
    };

    for width in [12usize, 30, 50, 80, 120] {
        let spans = overscroll_fit_facts_with_activity(&empty_facts, &summary, true, false, width);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.width() <= width, "width={width}: {text:?}");
        assert!(
            !text.starts_with(" │ ") && !text.contains(" │ "),
            "width={width} emitted orphan separator with empty facts: {text:?}"
        );
        assert!(text.contains("⚠1"), "width={width}: {text:?}");
    }
}
