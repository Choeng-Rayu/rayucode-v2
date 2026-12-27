use super::*;
use rayucode_protocol::{ProjectActivitySummary, SwarmMemberRuntime};

fn plain_spans(spans: &[Span<'_>]) -> String {
    spans.iter().map(|s| s.content.as_ref()).collect()
}

fn base_member() -> SwarmMemberStatus {
    SwarmMemberStatus {
        session_id: "sess-12345678".to_string(),
        friendly_name: Some("worker-auth".to_string()),
        status: "running".to_string(),
        ..Default::default()
    }
}

#[test]
fn truncate_cells_handles_zero_one_cjk_and_emoji() {
    assert_eq!(truncate_cells_with_ellipsis("hello", 0), "");
    assert_eq!(truncate_cells_with_ellipsis("hello", 1), "…");
    assert_eq!(truncate_cells_with_ellipsis("hello", 5), "hello");
    assert_eq!(truncate_cells_with_ellipsis("hello world", 5), "hell…");

    // CJK double-width characters (each 2 display cells).
    let cjk = "日本語エージェントテスト";
    for max in 0..=24 {
        let out = truncate_cells_with_ellipsis(cjk, max);
        assert!(
            UnicodeWidthStr::width(out.as_str()) <= max,
            "CJK overflow at max={max}: {out:?} (w={})",
            UnicodeWidthStr::width(out.as_str())
        );
    }

    // Wide emojis.
    let emoji = "🐝🔥🚀プロジェクト🎉";
    for max in 0..=20 {
        let out = truncate_cells_with_ellipsis(emoji, max);
        assert!(
            UnicodeWidthStr::width(out.as_str()) <= max,
            "emoji overflow at max={max}: {out:?} (w={})",
            UnicodeWidthStr::width(out.as_str())
        );
    }
}

#[test]
fn clamp_line_to_width_never_exceeds_max_cells() {
    let line = Line::from(vec![
        Span::styled("🐝 ", Style::default().fg(rgb(255, 200, 100))),
        Span::styled(
            "日本語ワーカー",
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(" · "),
        Span::styled("⚠ perm: cargo test --workspace", Style::default()),
    ]);
    for max in 0..=60 {
        let clamped = clamp_line_to_width(line.clone(), max);
        let text = plain_spans(&clamped.spans);
        let w = UnicodeWidthStr::width(text.as_str());
        assert!(
            w <= max,
            "clamped line exceeded max={max}: w={w}, text={text:?}"
        );
        if max >= 1 && line.width() > max {
            assert!(
                text.ends_with('…'),
                "expected ellipsis at max={max}: {text:?}"
            );
        }
    }
}

#[test]
fn format_elapsed_compact_buckets() {
    assert_eq!(format_elapsed_compact(0), "0s");
    assert_eq!(format_elapsed_compact(8), "8s");
    assert_eq!(format_elapsed_compact(59), "59s");
    assert_eq!(format_elapsed_compact(60), "1m00s");
    assert_eq!(format_elapsed_compact(102), "1m42s");
    assert_eq!(format_elapsed_compact(3600), "1h00m");
    assert_eq!(format_elapsed_compact(7500), "2h05m");
}

#[test]
fn format_agent_live_activity_priority_ordering() {
    // 1. Attention beats everything (stalled, tool+intent, batch, phase, wait).
    let mut m = base_member();
    m.runtime = SwarmMemberRuntime {
        pending_attention: Some(AgentAttention {
            kind: AgentAttentionKind::Permission,
            summary: "bash `cargo test`".into(),
            request_id: Some("req-1".into()),
            since_epoch_ms: Some(1_000),
        }),
        stalled_secs: Some(95),
        live_status: Some(SwarmLiveStatus {
            phase: "streaming".into(),
            tool_name: Some("edit".into()),
            tool_intent: Some("ui_input.rs".into()),
            batch_progress: Some((3, 8)),
            output_tps_milli: Some(48_200),
            ..Default::default()
        }),
        wait_reason: Some("waiting on worker-b".into()),
        ..Default::default()
    };
    let a = format_agent_live_activity(&m);
    assert_eq!(a.summary, "⚠ perm: bash `cargo test`");
    assert!(a.is_attention);
    assert!(!a.is_active);
    assert!(!a.is_failed);

    // Attention variants: question, stdin, stalled, failed.
    m.runtime.pending_attention = Some(AgentAttention {
        kind: AgentAttentionKind::Question,
        summary: "Pick auth strategy".into(),
        request_id: None,
        since_epoch_ms: None,
    });
    assert_eq!(
        format_agent_live_activity(&m).summary,
        "⚠ question: Pick auth strategy"
    );

    m.runtime.pending_attention = Some(AgentAttention {
        kind: AgentAttentionKind::Stdin,
        summary: "Enter passphrase".into(),
        request_id: None,
        since_epoch_ms: None,
    });
    assert_eq!(
        format_agent_live_activity(&m).summary,
        "⚠ stdin: Enter passphrase"
    );

    m.runtime.pending_attention = Some(AgentAttention {
        kind: AgentAttentionKind::Failed,
        summary: "exit 1".into(),
        request_id: None,
        since_epoch_ms: None,
    });
    let failed = format_agent_live_activity(&m);
    assert_eq!(failed.summary, "✗ exit 1");
    assert!(failed.is_failed);
    assert!(failed.is_attention);

    // 2. Stalled beats tool+intent, batch, phase, wait.
    m.runtime.pending_attention = None;
    let stalled = format_agent_live_activity(&m);
    assert_eq!(stalled.summary, "⚠ stalled 1m35s");
    assert!(stalled.is_attention);
    assert!(!stalled.is_active);

    // 3a. Tool + intent beats phase + wait.
    m.runtime.stalled_secs = None;
    m.runtime.live_status.as_mut().unwrap().batch_progress = None;
    let tool = format_agent_live_activity(&m);
    assert_eq!(tool.summary, "edit ui_input.rs");
    assert!(tool.is_active);
    assert!(!tool.is_attention);

    // 3b. Batch progress without tool name beats phase + wait.
    {
        let ls = m.runtime.live_status.as_mut().unwrap();
        ls.tool_name = None;
        ls.tool_intent = None;
        ls.batch_progress = Some((3, 8));
    }
    let batch = format_agent_live_activity(&m);
    assert_eq!(batch.summary, "batch 3/8");
    assert!(batch.is_active);

    // 4. Phase + tps beats wait_reason / status.
    {
        let ls = m.runtime.live_status.as_mut().unwrap();
        ls.batch_progress = None;
        ls.phase = "streaming".into();
        ls.output_tps_milli = Some(48_200);
    }
    let streaming = format_agent_live_activity(&m);
    assert_eq!(streaming.summary, "streaming · 48 tps");
    assert!(streaming.is_active);

    {
        let ls = m.runtime.live_status.as_mut().unwrap();
        ls.phase = "thinking".into();
        ls.output_tps_milli = None;
    }
    assert_eq!(format_agent_live_activity(&m).summary, "thinking");

    // 5. Wait reason beats raw status.
    m.runtime.live_status = None;
    let wait = format_agent_live_activity(&m);
    assert_eq!(wait.summary, "waiting: waiting on worker-b");
    assert!(!wait.is_active);

    // 6. Lifecycle status fallback.
    m.runtime.wait_reason = None;
    m.status = "completed".into();
    assert_eq!(format_agent_live_activity(&m).summary, "completed");

    m.status = "ready".into();
    assert_eq!(format_agent_live_activity(&m).summary, "idle");

    m.status = "failed".into();
    let raw_fail = format_agent_live_activity(&m);
    assert_eq!(raw_fail.summary, "failed");
    assert!(raw_fail.is_failed);
}

#[test]
fn format_subagent_live_activity_uses_shared_live_status() {
    let mut sub = SubagentActivityItem {
        subagent_id: "sub-1".into(),
        parent_session_id: "sess-1".into(),
        kind: "subagent".into(),
        label: "explore".into(),
        role: "explorer".into(),
        status: "running".into(),
        live_status: Some(SwarmLiveStatus {
            phase: "tool".into(),
            tool_name: Some("grep".into()),
            tool_intent: Some("\"oauth\"".into()),
            ..Default::default()
        }),
        started_at_ms: 0,
    };
    let f = format_subagent_live_activity(&sub);
    assert_eq!(f.summary, "grep \"oauth\"");
    assert!(f.is_active);

    sub.status = "failed".into();
    sub.live_status.as_mut().unwrap().status_detail = Some("timeout".into());
    let failed = format_subagent_live_activity(&sub);
    assert_eq!(failed.summary, "✗ timeout");
    assert!(failed.is_failed);
}

#[test]
fn footer_badge_empty_when_idle_and_no_return_session() {
    let empty = ProjectActivitySummary::default();
    assert!(!has_activity_footer_badge(&empty, false));
    assert!(render_activity_footer_badge(&empty, false, 120).is_empty());
    assert!(render_activity_footer_badge(&empty, false, 35).is_empty());
    assert!(render_activity_footer_badge_with_focus(&empty, false, true, 120).is_empty());
    // Return session alone renders a badge.
    assert!(has_activity_footer_badge(&empty, true));
    assert!(!render_activity_footer_badge(&empty, true, 80).is_empty());
    // Whitespace-only runtime note is treated as empty.
    let blank_note = ProjectActivitySummary {
        active_runtime_note: Some("   \n\t ".into()),
        ..Default::default()
    };
    assert!(!has_activity_footer_badge(&blank_note, false));
}

#[test]
fn footer_badge_compaction_ladder_and_attention_preservation() {
    let summary = ProjectActivitySummary {
        active_agents: 3,
        total_agents: 4,
        running_bg_tasks: 2,
        active_watchers: 0,
        active_runners: 1,
        attention_count: 1,
        primary_attention: Some(AgentAttention {
            kind: AgentAttentionKind::Permission,
            summary: "日本語テスト長いコマンド実行確認 🚀🔥".into(),
            request_id: Some("r1".into()),
            since_epoch_ms: None,
        }),
        active_runtime_note: Some("⚙ ビルド実行中非常に長いステータス通知テスト".into()),
    };

    for width in [2usize, 6, 15, 35, 45, 60, 80, 120, 160] {
        for has_return in [false, true] {
            for focused in [false, true] {
                let spans =
                    render_activity_footer_badge_with_focus(&summary, has_return, focused, width);
                let text = plain_spans(&spans);
                let disp = UnicodeWidthStr::width(text.as_str());
                assert!(
                    disp <= width,
                    "footer badge exceeded width={width} (has_return={has_return}, focused={focused}): disp={disp} text={text:?}"
                );
                assert!(
                    !text.contains('\n') && !text.contains('\r'),
                    "footer badge must be single row: {text:?}"
                );
                assert!(
                    text.contains("⚠1"),
                    "attention must never be dropped at width={width} (has_return={has_return}, focused={focused}): {text:?}"
                );
                if focused {
                    assert!(
                        spans
                            .iter()
                            .all(|span| span.style.bg == Some(selection_bg_color())),
                        "focused badge spans must all share selection_bg_color at width={width}: {spans:?}"
                    );
                } else {
                    assert!(
                        spans.iter().all(|span| span.style.bg.is_none()),
                        "unfocused badge spans must not set a selection background: {spans:?}"
                    );
                }
            }
        }
    }

    // Verify wide unfocused tier includes full descriptive labels and Alt+N hint.
    let wide = plain_spans(&render_activity_footer_badge(&summary, true, 160));
    assert!(wide.contains("↩ Alt+B"), "wide={wide:?}");
    assert!(wide.contains("🐝 3 active"), "wide={wide:?}");
    assert!(wide.contains("2 bg"), "wide={wide:?}");
    assert!(wide.contains("1 runner"), "wide={wide:?}");
    assert!(wide.contains("⚠1 perm"), "wide={wide:?}");
    assert!(wide.contains("Alt+N"), "wide={wide:?}");

    // Verify wide focused tier highlights with leading chevron and Enter action hint.
    let wide_focused = plain_spans(&render_activity_footer_badge_with_focus(
        &summary, false, true, 160,
    ));
    assert!(
        wide_focused.starts_with("▸ "),
        "wide_focused={wide_focused:?}"
    );
    assert!(
        wide_focused.contains("🐝 3 active"),
        "wide_focused={wide_focused:?}"
    );
    assert!(
        wide_focused.contains("2 bg"),
        "wide_focused={wide_focused:?}"
    );
    assert!(
        wide_focused.contains("⚠1 perm"),
        "wide_focused={wide_focused:?}"
    );
    assert!(
        wide_focused.ends_with("Enter"),
        "wide_focused={wide_focused:?}"
    );
    assert!(
        !wide_focused.contains("Alt+N"),
        "wide_focused={wide_focused:?}"
    );

    // Ultra-narrow 2 cells still keeps `⚠1` in both unfocused and focused states.
    let tiny = plain_spans(&render_activity_footer_badge(&summary, true, 2));
    assert_eq!(tiny, "⚠1");
    let tiny_focused = plain_spans(&render_activity_footer_badge_with_focus(
        &summary, true, true, 2,
    ));
    assert_eq!(tiny_focused, "⚠1");
}
