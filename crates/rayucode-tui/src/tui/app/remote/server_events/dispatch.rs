use super::*;

pub(in crate::tui::app) fn handle_server_event(
    app: &mut App,
    event: ServerEvent,
    remote: &mut impl RemoteEventState,
) -> bool {
    match &event {
        ServerEvent::PermissionModeChanged { session_id, mode } => {
            let matches_current = session_id.is_empty()
                || app.remote_session_id.is_none()
                || app
                    .remote_session_id
                    .as_deref()
                    .is_some_and(|sid| sid == session_id)
                || app.session.id == *session_id;
            if matches_current {
                let changed = app.permission_mode != *mode;
                app.permission_mode = *mode;
                if *mode == crate::protocol::PermissionMode::Orchestrator {
                    app.set_swarm_feature_enabled(true);
                }
                if changed {
                    app.set_status_notice(App::permission_mode_status_notice(*mode));
                }
            }
            return true;
        }
        ServerEvent::PermissionRequest {
            session_id,
            request_id,
            tool_name,
            description,
            risk_tier,
            input,
            origin_session_id,
        } => {
            app.wake_idle_hibernation_for("permission");
            let mut prompt = crate::tui::app::permission_dialog::PendingPermissionPrompt::new(
                session_id.clone(),
                request_id.clone(),
                tool_name.clone(),
                description.clone(),
                risk_tier.clone(),
                input,
            );
            app.name_asking_agent(&mut prompt, origin_session_id.as_deref());
            app.maybe_notify_needs_input(
                "Permission needed",
                &format!("{tool_name}: {}", prompt.description),
            );
            if let Some(dialog) = &mut app.permission_dialog {
                dialog.enqueue(prompt);
            } else {
                app.permission_dialog = Some(
                    crate::tui::app::permission_dialog::PermissionDialog::new(prompt),
                );
            }
            return true;
        }
        ServerEvent::Ack { id } if app.activity_dashboard.board.answer_arrived(*id) => {
            app.last_stream_activity = Some(Instant::now());
            return true;
        }
        ServerEvent::Error { id, message, .. } if app.board_answer_failed(*id, message) => {
            return true;
        }
        ServerEvent::Ack { id }
            if app
                .permission_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.submitted == Some(*id)) =>
        {
            app.last_stream_activity = Some(Instant::now());
            let keep_open = app
                .permission_dialog
                .as_mut()
                .is_some_and(|dialog| dialog.advance());
            if !keep_open {
                app.permission_dialog = None;
            }
            return true;
        }
        ServerEvent::Error { id, message, .. }
            if app
                .permission_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.submitted == Some(*id)) =>
        {
            let stale_or_closed = message.contains("Unknown or closed permission request")
                || message.contains("Permission request was cancelled")
                || message.contains("Permission request belongs to another session");
            if stale_or_closed {
                let keep_open = app
                    .permission_dialog
                    .as_mut()
                    .is_some_and(|dialog| dialog.advance());
                if !keep_open {
                    app.permission_dialog = None;
                }
            } else if let Some(dialog) = &mut app.permission_dialog {
                dialog.submitted = None;
                dialog.error = Some(message.clone());
            }
            return true;
        }
        ServerEvent::QuestionRequest {
            session_id,
            request_id,
            questions,
            ..
        } if !questions.is_empty() => {
            app.wake_idle_hibernation_for("question");
            app.question_dialog = Some(crate::tui::app::question::QuestionDialog::new(
                session_id.clone(),
                request_id.clone(),
                questions.clone(),
            ));
            app.maybe_notify_needs_input("Rayu has a question", &questions[0].question);
            return true;
        }
        ServerEvent::QuestionClosed {
            session_id,
            request_id,
            reason,
        } => {
            if app.question_dialog.as_ref().is_some_and(|dialog| {
                dialog.session_id == *session_id && dialog.request_id == *request_id
            }) && let Some(dialog) = app.question_dialog.take()
            {
                // Resume the stream watchdog with a fresh budget after the
                // human wait, even if the next provider call starts slowly.
                app.last_stream_activity = Some(Instant::now());
                if *reason == rayucode_tool_types::questions::QuestionCloseReason::Answered {
                    app.push_display_message(DisplayMessage::system(dialog.summary()));
                }
            }
            return true;
        }
        ServerEvent::Error { id, message, .. }
            if app
                .question_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.submitted == Some(*id)) =>
        {
            if let Some(dialog) = &mut app.question_dialog {
                dialog.submitted = None;
                dialog.error = Some(message.clone());
            }
            return true;
        }
        _ => {}
    }
    // Route mutation errors are control responses, not failed conversation
    // turns. Handle them before the scoped-turn terminal fence.
    if let ServerEvent::Error { id, message, .. } = &event
        && app.pending_automatic_failover_request_id == Some(*id)
    {
        super::fail_pending_automatic_failover(app, message);
        return true;
    }
    if let ServerEvent::Error { id, message, .. } = &event
        && app.pending_remote_file_change_request_ids.remove(id)
    {
        app.handle_remote_file_change_error(message);
        return true;
    }
    if let ServerEvent::Done { id } = &event
        && app.activity_dashboard.pending_control_ids.remove(id)
    {
        if let Some(notice) = app
            .activity_dashboard
            .pending_control_done_notices
            .remove(id)
        {
            app.activity_dashboard.status_banner = Some(notice.clone());
            app.set_status_notice(notice);
        }
        return true;
    }
    if let ServerEvent::Done { id } = &event
        && app.activity_dashboard.consume_retired_control_done_id(*id)
    {
        return false;
    }
    if let ServerEvent::Error { id, message, .. } = &event
        && app.activity_dashboard.pending_control_ids.remove(id)
    {
        app.activity_dashboard
            .pending_control_done_notices
            .remove(id);
        app.activity_dashboard.status_banner = Some(message.clone());
        app.set_status_notice(message.clone());
        return true;
    }
    let (event, identity) = match event {
        ServerEvent::TurnState {
            session_id,
            runtime_generation,
            turn_id,
            latest_turn_id,
        } => {
            if app.remote_turn_fence.bootstrap(
                session_id,
                runtime_generation,
                latest_turn_id,
                turn_id,
            ) {
                if !app
                    .deferred_stream_done_identity
                    .as_ref()
                    .is_some_and(|identity| app.remote_turn_fence.is_latest(identity))
                {
                    app.deferred_stream_done_id = None;
                    app.deferred_stream_done_identity = None;
                }
                if app.remote_turn_fence.active.is_none()
                    && app.current_message_id.is_none()
                    && app.deferred_stream_done_id.is_none()
                {
                    let changed = app.is_processing;
                    app.is_processing = false;
                    app.status = ProcessingStatus::Idle;
                    app.processing_started = None;
                    app.remote_resume_activity = None;
                    return changed;
                }
            }
            return false;
        }
        ServerEvent::TurnStarted { identity } => {
            let same_turn = app.remote_turn_fence.accepts(&identity);
            if !app.remote_turn_fence.start(&identity) {
                return false;
            }
            if !same_turn {
                app.deferred_stream_done_id = None;
                app.deferred_stream_done_identity = None;
            }
            app.is_processing = true;
            app.processing_started.get_or_insert_with(Instant::now);
            app.last_stream_activity = Some(Instant::now());
            app.status = ProcessingStatus::Streaming;
            return true;
        }
        ServerEvent::TurnEvent { identity, event } => {
            let paced_replay = matches!(&*event, ServerEvent::Done { .. })
                && app.deferred_stream_done_identity.as_ref() == Some(&identity)
                && app.remote_turn_fence.is_latest(&identity);
            if !app.remote_turn_fence.accepts(&identity)
                && !paced_replay
                && !(matches!(&*event, ServerEvent::Interrupted)
                    && app.remote_turn_fence.is_latest(&identity))
            {
                return false;
            }
            // Nested scopes could otherwise bypass this one validation boundary.
            if matches!(
                &*event,
                ServerEvent::TurnState { .. }
                    | ServerEvent::TurnStarted { .. }
                    | ServerEvent::TurnEvent { .. }
            ) {
                return false;
            }
            (*event, Some(identity))
        }
        event => (event, None),
    };
    if identity.is_none()
        && app.remote_turn_fence.scoped()
        && matches!(
            &event,
            ServerEvent::Interrupted
                | ServerEvent::TextDelta { .. }
                | ServerEvent::TextReplace { .. }
                | ServerEvent::TextSuffixReplace { .. }
                | ServerEvent::ReasoningDelta { .. }
                | ServerEvent::ReasoningDone { .. }
                | ServerEvent::ToolStart { .. }
                | ServerEvent::ToolInput { .. }
                | ServerEvent::ToolExec { .. }
                | ServerEvent::ToolDone { .. }
                | ServerEvent::BashProgress { .. }
                | ServerEvent::BatchProgress { .. }
                | ServerEvent::ConnectionPhase { .. }
                | ServerEvent::StatusDetail { .. }
        )
    {
        return false;
    }
    let terminal = matches!(&event, ServerEvent::Done { .. } | ServerEvent::Error { .. });
    // Unscoped control errors belong to specific client requests (rewind, split,
    // clear, feature/model/session controls) and must surface cleanly without
    // disturbing any active scoped turn or falling into prompt-retry handlers.
    let mut clear_completed = false;
    if terminal && identity.is_none() {
        if let ServerEvent::Done { id } = &event {
            remote.finish_split_request(*id);
            if remote.finish_subagent_request(*id) {
                // The success path must clear the "starting subagent" status
                // just like the error path does; otherwise the dashboard keeps a
                // phantom running subagent and the footer over-counts agents.
                app.subagent_status = None;
            }
            if remote.finish_clear_request(*id) {
                // `/clear` replaces the session with a brand-new empty session
                // via `SessionId` + `Done` (no `History` frame). Unblock the
                // history gate so the new session accepts prompts immediately
                // even if the prior connection had not yet received History.
                remote.mark_history_loaded();
                app.clear_remote_history_wait();
                app.clear_remote_startup_phase();
                app.pending_reload_reconnect_status = None;
                app.pending_reload_session_id = None;
                clear_completed = true;
            }
            remote.finish_control_request(*id);
        } else if let ServerEvent::Error { id, message, .. } = &event {
            remote.finish_clear_request(*id);
            if app.pending_agent_model_request_id == Some(*id) {
                return handle_server_event_inner(app, event, remote);
            }
            if app.usage_reset.invalidate_requests.remove(id).is_some() {
                app.push_display_message(DisplayMessage::error(format!(
                    "Reset result is unchanged, but the daemon usage cache could not be refreshed: {message}. Reconnect to refresh daemon state."
                )));
                return true;
            }
            if remote.finish_runtime_command(*id) {
                app.push_display_message(DisplayMessage::error(message.clone()));
                return true;
            }
            if app
                .pending_remote_rewind_notice
                .as_ref()
                .is_some_and(|notice| notice.request_id == Some(*id))
            {
                app.pending_remote_rewind_notice = None;
                remote.mark_history_loaded();
                remote.finish_control_request(*id);
                app.push_display_message(DisplayMessage::error(message.clone()));
                app.set_status_notice("Rewind failed");
                return true;
            }
            if remote.finish_split_request(*id) {
                remote.finish_control_request(*id);
                super::input_dispatch::finish_remote_split_launch(app);
                app.pending_split_request = false;
                app.pending_transfer_request = false;
                app.pending_split_started_at = None;
                app.pending_split_startup_message = None;
                app.pending_split_parent_session_id = None;
                app.pending_split_prompt = None;
                app.pending_split_model_override = None;
                app.pending_split_provider_key_override = None;
                app.pending_split_label = None;
                app.push_display_message(DisplayMessage::error(message.clone()));
                app.set_status_notice("Split failed");
                return true;
            }
            if remote.finish_subagent_request(*id) {
                remote.finish_control_request(*id);
                app.subagent_status = None;
                app.push_display_message(DisplayMessage::error(message.clone()));
                app.set_status_notice("Subagent failed");
                return true;
            }
            if remote.finish_control_request(*id) {
                app.push_display_message(DisplayMessage::error(message.clone()));
                return true;
            }
        }
    }
    // Legacy control errors still use Error. Let their request-owned handlers
    // run, but never let an unscoped terminal settle an identity-aware turn.
    if terminal && identity.is_none() && app.remote_turn_fence.scoped() {
        if let ServerEvent::Done { id } | ServerEvent::Error { id, .. } = &event {
            if app.current_message_id == Some(*id) {
                if app.remote_turn_fence.active.is_none() {
                    // Validation/auth failures and synthetic control completions
                    // occur before turn acceptance, so they have no turn scope.
                    let rejected_id = *id;
                    let redraw = handle_server_event_inner(app, event, remote);
                    if !app.is_processing && app.current_message_id == Some(rejected_id) {
                        app.current_message_id = None;
                    }
                    return redraw;
                }
                if let ServerEvent::Error { message, .. } = &event {
                    let recovered = recover_rejected_queued_continuation(app);
                    if !recovered {
                        app.restore_failed_input_to_box();
                    }
                    app.clear_pending_remote_retry();
                    app.current_message_id = None;
                    remote.clear_pending();
                    // The rejected request never acquired this running turn.
                    // Preserve its stream, timing and identity-owned busy state.
                    app.is_processing = true;
                    if matches!(app.status, ProcessingStatus::Sending) {
                        app.status = ProcessingStatus::Thinking(Instant::now());
                    }
                    app.remote_resume_activity = Some(RemoteResumeActivity {
                        session_id: app.remote_session_id.as_deref().unwrap_or("").to_owned(),
                        observed_at: Instant::now(),
                        current_tool_name: None,
                    });
                    app.push_display_message(DisplayMessage::error(message.clone()));
                    return true;
                }
            }
            if let ServerEvent::Done { id } = &event
                && app.usage_reset.invalidate_requests.remove(id).is_some()
            {
                app.usage_reset.refresh_usage = true;
                return true;
            }
        }
        return clear_completed;
    }
    let redraw = handle_server_event_inner(app, event, remote) || clear_completed;
    if let Some(identity) = identity
        && terminal
    {
        if app.deferred_stream_done_id.is_some() {
            app.deferred_stream_done_identity = Some(identity);
        } else {
            app.remote_turn_fence.complete(&identity);
            app.deferred_stream_done_identity = None;
        }
    }
    redraw
}
