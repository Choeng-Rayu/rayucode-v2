use super::*;
use crate::protocol::{
    AgentAttention, AgentAttentionKind, BackgroundTaskActivityItem, ProjectActivitySnapshot,
    ProjectActivitySummary, SubagentActivityItem, SwarmMemberStatus,
};
use crate::tui::app::tests::create_test_app;
use crate::tui::{BackgroundTaskRow, BackgroundTaskRowStatus, DisplayMessage};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rayucode_tui_render::activity_dashboard::{ActivityRowKind, ActivityTab};

fn seed_activity_snapshot(app: &mut App) {
    let mut failed_worker = SwarmMemberStatus {
        session_id: "ses_worker_fail".to_string(),
        friendly_name: Some("worker-fail".to_string()),
        status: "failed".to_string(),
        report_back_to_session_id: Some("ses_coord".to_string()),
        ..Default::default()
    };
    failed_worker.runtime.pending_attention = Some(AgentAttention {
        kind: AgentAttentionKind::Failed,
        summary: "cargo test failed".to_string(),
        request_id: None,
        since_epoch_ms: None,
    });

    app.activity_dashboard
        .apply_snapshot(ProjectActivitySnapshot {
            summary: ProjectActivitySummary {
                active_agents: 0,
                total_agents: 3,
                running_bg_tasks: 1,
                active_watchers: 0,
                active_runners: 0,
                attention_count: 1,
                primary_attention: failed_worker.runtime.pending_attention.clone(),
                active_runtime_note: None,
            },
            my_swarm_members: vec![
                SwarmMemberStatus {
                    session_id: "ses_coord".to_string(),
                    friendly_name: Some("coord".to_string()),
                    status: "ready".to_string(),
                    ..Default::default()
                },
                failed_worker,
            ],
            subagents: vec![SubagentActivityItem {
                subagent_id: "sub_explore_1".to_string(),
                parent_session_id: "ses_coord".to_string(),
                kind: "subagent".to_string(),
                label: "explore".to_string(),
                role: "explorer".to_string(),
                status: "running".to_string(),
                live_status: None,
                started_at_ms: 0,
            }],
            background_tasks: vec![BackgroundTaskActivityItem {
                task_id: "bg_build_1".to_string(),
                tool_name: "bash".to_string(),
                display_name: Some("cargo test --workspace".to_string()),
                session_id: "ses_coord".to_string(),
                owner_label: Some("coord".to_string()),
                status: "running".to_string(),
                elapsed_secs: 12,
                progress_percent: None,
                progress_label: Some("running tests".to_string()),
                stalled: false,
                exit_code: None,
                is_watcher: false,
                waiting_for: Vec::new(),
            }],
            ..Default::default()
        });
}

#[test]
fn down_and_pagedown_scroll_first_then_select_footer_and_enter_opens_dashboard_local() {
    let mut app = create_test_app();
    seed_activity_snapshot(&mut app);

    // Populate transcript and pause scroll above bottom so downward keys scroll first.
    for i in 0..40 {
        app.push_display_message(DisplayMessage::assistant(format!(
            "line {i} with enough content to scroll cleanly"
        )));
    }
    app.auto_scroll_paused = true;
    app.scroll_offset = 0;

    // First PageDown scrolls chat toward bottom without focusing the footer yet.
    app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
        .unwrap();
    assert!(
        !app.is_footer_activity_focused(),
        "scrolling down while above bottom must not jump straight to footer"
    );

    // Keep pressing PageDown until the viewport reaches bottom and selects the footer badge.
    for _ in 0..10 {
        if app.is_footer_activity_focused() {
            break;
        }
        app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
            .unwrap();
    }
    assert!(
        !app.auto_scroll_paused,
        "viewport must reach bottom before footer selection"
    );
    assert!(
        app.is_footer_activity_focused(),
        "PageDown at bottom must select the footer activity badge"
    );

    // Additional Down / PageDown presses stay selected idempotently.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
        .unwrap();
    assert!(app.is_footer_activity_focused());
    assert!(!app.activity_dashboard.open);

    // Pressing Enter opens the shared Project Activity Dashboard showing both
    // background tasks and subagent/swarm rows, and clears footer focus.
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(!app.is_footer_activity_focused());
    assert!(app.activity_dashboard.open);
    assert_eq!(app.activity_dashboard.active_tab, ActivityTab::All);

    let (rows, _) = app.activity_dashboard_rows();
    assert!(
        rows.iter()
            .any(|r| matches!(&r.kind, ActivityRowKind::BackgroundTask { item } if item.task_id == "bg_build_1")),
        "dashboard must include background tasks"
    );
    assert!(
        rows.iter()
            .any(|r| matches!(&r.kind, ActivityRowKind::Subagent { item, .. } if item.subagent_id == "sub_explore_1")),
        "dashboard must include subagent work"
    );
}

#[test]
fn pagedown_and_down_select_footer_and_open_dashboard_over_remote_path() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();

    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("ses_coord".to_string());
    seed_activity_snapshot(&mut app);

    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, _writer) = peer.into_split();
    let mut reader = tokio::io::BufReader::new(reader);

    rt.block_on(async {
        // 1. PageDown at bottom selects the footer activity badge.
        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(app.is_footer_activity_focused());
        assert!(!app.activity_dashboard.open);

        // 2. Enter opens the Activity Dashboard and enqueues server subscription + snapshot.
        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(app.activity_dashboard.open);
        assert!(!app.is_footer_activity_focused());

        crate::tui::app::remote::flush_pending_activity_dashboard_actions(&mut app, &mut remote)
            .await;

        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let req: crate::protocol::Request = serde_json::from_str(&line).unwrap();
        assert!(matches!(
            req,
            crate::protocol::Request::SubscribeProjectActivity { enabled: true, .. }
        ));

        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let req: crate::protocol::Request = serde_json::from_str(&line).unwrap();
        assert!(matches!(
            req,
            crate::protocol::Request::GetProjectActivity { .. }
        ));

        // 3. Close dashboard via Esc and re-select footer using Down arrow.
        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(!app.activity_dashboard.open);

        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(app.is_footer_activity_focused());

        // 4. Esc while processing only unfocuses the footer; it must NOT cancel the remote turn.
        app.is_processing = true;
        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(!app.is_footer_activity_focused());
        assert!(app.remote_interrupt_ack_deadline.is_none());

        // 5. Typing a character while focused unfocuses footer and inserts into composer.
        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(app.is_footer_activity_focused());
        crate::tui::app::remote::handle_remote_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            &mut remote,
        )
        .await
        .unwrap();
        assert!(!app.is_footer_activity_focused());
        assert_eq!(app.input, "k");
    });
}

#[test]
fn multiline_input_and_prompt_history_complete_before_selecting_footer() {
    let mut app = create_test_app();
    seed_activity_snapshot(&mut app);

    // Multiline draft: Down moves across lines first, then selects footer preserving draft.
    app.input = "first line\nsecond line".to_string();
    app.cursor_pos = 0;

    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(
        !app.is_footer_activity_focused(),
        "Down from line 1 must move to line 2 instead of focusing footer"
    );
    assert!(app.cursor_pos >= "first line\n".len());

    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(
        app.is_footer_activity_focused(),
        "Down from the last composer line must select the footer badge"
    );
    assert_eq!(app.input, "first line\nsecond line");

    // Enter opens dashboard without submitting or wiping the draft.
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(app.activity_dashboard.open);
    assert_eq!(app.input, "first line\nsecond line");
    app.close_activity_dashboard();

    // Prompt history: Down finishes walking forward through history before selecting footer.
    app.input.clear();
    app.cursor_pos = 0;
    app.persisted_prompt_history =
        Some(vec!["older prompt".to_string(), "newer prompt".to_string()]);

    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "newer prompt");
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "older prompt");

    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "newer prompt");
    assert!(!app.is_footer_activity_focused());

    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.input.is_empty());
    assert!(!app.is_footer_activity_focused());

    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(
        app.is_footer_activity_focused(),
        "Down after exiting prompt history must select the footer badge"
    );
}

#[test]
fn up_pageup_esc_paste_and_typing_return_focus_without_side_effects() {
    let mut app = create_test_app();
    seed_activity_snapshot(&mut app);
    app.persisted_prompt_history = Some(vec!["previous prompt".to_string()]);
    app.input = "keep my draft".to_string();
    app.cursor_pos = app.input.len();

    // Up unfocuses without entering prompt history or scrolling.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert!(!app.is_footer_activity_focused());
    assert_eq!(app.input, "keep my draft");
    assert!(!app.auto_scroll_paused);

    // PageUp unfocuses without scrolling up.
    app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
        .unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::PageUp, KeyModifiers::NONE).unwrap();
    assert!(!app.is_footer_activity_focused());
    assert!(!app.auto_scroll_paused);

    // Esc while processing unfocuses without requesting cancel or clearing draft.
    app.is_processing = true;
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(!app.is_footer_activity_focused());
    assert!(!app.cancel_requested);
    assert_eq!(app.input, "keep my draft");
    app.is_processing = false;

    // Alt+N while focused still toggles the dashboard cleanly.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::Char('n'), KeyModifiers::ALT)
        .unwrap();
    assert!(app.activity_dashboard.open);
    assert!(!app.is_footer_activity_focused());
    app.close_activity_dashboard();

    // Typing a printable character unfocuses and appends to draft.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::Char('!'), KeyModifiers::NONE)
        .unwrap();
    assert!(!app.is_footer_activity_focused());
    assert_eq!(app.input, "keep my draft!");

    // Paste clears footer focus cleanly.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_paste(" pasted".to_string());
    assert!(!app.is_footer_activity_focused());
    assert_eq!(app.input, "keep my draft! pasted");
}

#[test]
fn empty_summary_modified_keys_stale_focus_sync_and_local_bg_fallback() {
    let mut app = create_test_app();

    // With no active/idle project activity and no return session, Down/PageDown never focus footer.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
        .unwrap();
    assert!(!app.is_footer_activity_focused());

    // Local background task fallback makes footer selectable and Enter shows it in dashboard.
    app.background_task_rows.push(BackgroundTaskRow {
        task_id: "bg_local_1".to_string(),
        label: "cargo build".to_string(),
        status: BackgroundTaskRowStatus::Running,
        percent: Some(40.0),
        completed_at: None,
    });
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(app.activity_dashboard.open);
    let (rows, _) = app.activity_dashboard_rows();
    assert!(
        rows.iter()
            .any(|r| matches!(&r.kind, ActivityRowKind::BackgroundTask { item } if item.task_id == "bg_local_1"))
    );
    app.close_activity_dashboard();
    app.background_task_rows.clear();

    // Local subagent fallback also makes footer selectable and displays subagent work on Enter.
    app.subagent_status = Some("exploring crates/rayucode-tui".to_string());
    app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
        .unwrap();
    assert!(app.is_footer_activity_focused());
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(app.activity_dashboard.open);
    let (rows, _) = app.activity_dashboard_rows();
    assert!(
        rows.iter().any(|r| matches!(
            &r.kind,
            ActivityRowKind::Subagent { item, .. } if item.subagent_id == "local-subagent"
        )),
        "dashboard must display local subagent work"
    );
    app.close_activity_dashboard();
    app.subagent_status = None;

    // Modified Down / PageDown chords must not focus the footer.
    seed_activity_snapshot(&mut app);
    for (code, mods) in [
        (KeyCode::Down, KeyModifiers::SHIFT),
        (KeyCode::PageDown, KeyModifiers::SHIFT),
        (KeyCode::Down, KeyModifiers::CONTROL),
        (KeyCode::Down, KeyModifiers::ALT),
    ] {
        app.handle_key(code, mods).unwrap();
        assert!(
            !app.is_footer_activity_focused(),
            "modified key ({code:?}, {mods:?}) must not focus footer"
        );
    }

    // Command suggestions popup prevents footer focus on Down/PageDown.
    app.input = "/".to_string();
    app.cursor_pos = 1;
    assert!(!app.command_suggestions().is_empty());
    app.handle_key(KeyCode::PageDown, KeyModifiers::NONE)
        .unwrap();
    assert!(!app.is_footer_activity_focused());
    app.input.clear();
    app.cursor_pos = 0;

    // Vanishing activity summary clears stale focus so a later badge does not resurrect focused.
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    assert!(app.is_footer_activity_focused());
    app.activity_dashboard
        .apply_summary(ProjectActivitySummary::default());
    app.sync_footer_activity_focus();
    assert!(!app.activity_dashboard.footer_focused);
    app.activity_dashboard
        .apply_summary(ProjectActivitySummary {
            running_bg_tasks: 1,
            ..Default::default()
        });
    assert!(
        !app.is_footer_activity_focused(),
        "new activity summary must not resurrect cleared footer focus"
    );
}
