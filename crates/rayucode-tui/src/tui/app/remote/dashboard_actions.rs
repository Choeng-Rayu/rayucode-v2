//! Sends what keys of the dashboard asked for. Keys only queue it, as they do
//! not own the connection.

use super::*;
use crate::tui::app::activity_dashboard::{DashboardRemoteAction, swarm_board};

pub(in crate::tui::app) async fn flush_pending_activity_dashboard_actions(
    app: &mut App,
    remote: &mut RemoteConnection,
) -> bool {
    let mut sent_any = app.activity_dashboard.flush_debounced_peek(Instant::now());
    while let Some(action) = app.activity_dashboard.pending_actions.pop_front() {
        sent_any = true;
        match action {
            DashboardRemoteAction::Subscribe(enabled) => {
                if let Err(err) = remote.subscribe_project_activity(enabled).await {
                    app.activity_dashboard.status_banner =
                        Some(format!("Activity subscribe failed: {err}"));
                }
            }
            DashboardRemoteAction::GetSnapshot { session_id } => {
                if let Err(err) = remote.get_project_activity(session_id.as_deref()).await {
                    app.activity_dashboard.status_banner =
                        Some(format!("Activity refresh failed: {err}"));
                }
            }
            DashboardRemoteAction::Peek(target) => {
                if let Err(err) = remote.peek_session(target).await {
                    app.activity_dashboard.status_banner = Some(format!("Peek failed: {err}"));
                }
            }
            DashboardRemoteAction::SwitchSession {
                target_session_id,
                allow_takeover,
            } => {
                if app.is_processing {
                    app.clear_local_streaming_state_for_session_switch();
                    remote.clear_pending();
                }
                match remote
                    .resume_session_with_takeover(&target_session_id, allow_takeover)
                    .await
                {
                    Ok(()) => {
                        let label = crate::id::extract_session_name(&target_session_id)
                            .map(str::to_string)
                            .unwrap_or_else(|| target_session_id.clone());
                        app.set_status_notice(format!("Session → {label}"));
                    }
                    Err(err) => {
                        app.push_display_message(DisplayMessage::error(format!(
                            "Failed to switch session: {err}"
                        )));
                        app.set_status_notice("Session switch failed");
                    }
                }
            }
            DashboardRemoteAction::CommMessage {
                from_session,
                to_session,
                to_swarm,
                message,
            } => match remote
                .comm_message(&from_session, &to_session, to_swarm.as_deref(), &message)
                .await
            {
                Ok(id) => {
                    app.activity_dashboard.pending_control_ids.insert(id);
                }
                Err(err) => {
                    app.activity_dashboard.status_banner = Some(format!("DM failed: {err}"));
                }
            },
            DashboardRemoteAction::CommStop {
                session_id,
                target_session_id,
                label,
            } => match remote.comm_stop(&session_id, &target_session_id).await {
                Ok(id) => {
                    app.activity_dashboard.pending_control_ids.insert(id);
                    app.activity_dashboard
                        .pending_control_done_notices
                        .insert(id, format!("Stopped {label}"));
                }
                Err(err) => {
                    app.activity_dashboard.status_banner = Some(format!("Stop failed: {err}"));
                }
            },
            DashboardRemoteAction::CommTaskControlRetry {
                session_id,
                task_id,
            } => match remote
                .comm_task_control(&session_id, &task_id, "retry")
                .await
            {
                Ok(id) => {
                    app.activity_dashboard.pending_control_ids.insert(id);
                }
                Err(err) => {
                    app.activity_dashboard.status_banner = Some(format!("Retry failed: {err}"));
                }
            },
            DashboardRemoteAction::CancelBackgroundTask { task_id } => {
                match remote.cancel_background_task(&task_id).await {
                    Ok(id) => {
                        app.activity_dashboard.pending_control_ids.insert(id);
                    }
                    Err(err) => {
                        app.activity_dashboard.status_banner =
                            Some(format!("Cancel task failed: {err}"));
                    }
                }
            }
            DashboardRemoteAction::Board(request) => swarm_board::send(app, remote, request).await,
        }
    }
    sent_any
}
